//! Durable, source-aware meeting analysis. This workflow never enrolls a voice.
use super::*;
use crate::{
    audio_locations::AudioFileIdentityReader,
    jobs::ProcessingOwnership,
    processing::{
        CheckpointAsr, CheckpointWorkflow, ProcessingError, ProcessingService, PublicationGroup,
        RunProcessingInput,
    },
    speakers::{
        EnrollmentCandidate, PinnedReceipt, REDIMNET2_B2, SpeakerService, SuggestSpeakerInput,
        capture_domain, reference_fingerprint,
    },
};
use jesinia_domain::recognition::{MatchPolicy, PinnedRules, ReferenceScoring};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnalysisModel {
    pub id: String,
    pub revision: String,
}
/// Explicit opt-in identity comparison for one new meeting plan. Absent means off.
///
/// Version 1 compares only verified references from the same capture domain and
/// the same embedding space, never from the recording under analysis, and counts
/// each recording as one unit of evidence.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RecognitionConfig {
    pub version: u32,
    pub embedding: AnalysisModel,
    pub scoring: ReferenceScoring,
    pub policy: MatchPolicy,
    /// Explicit floor, waived only when two people meet the evidence minimum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub single_candidate_minimum_score: Option<f64>,
}
impl RecognitionConfig {
    pub const VERSION: u32 = 1;
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.version != Self::VERSION {
            return Err(ValidationError(format!(
                "unsupported recognition configuration version {}",
                self.version
            )));
        }
        if self.embedding.id.trim().is_empty() || self.embedding.revision.trim().is_empty() {
            return Err(ValidationError(
                "recognition requires a pinned embedding model and revision".into(),
            ));
        }
        // Each model keeps its existing scoring method and evidence minimum.
        let (scoring, minimum_examples) = if self.embedding.id == REDIMNET2_B2 {
            (ReferenceScoring::StrongestIndependent, 2)
        } else {
            (ReferenceScoring::Mean, 1)
        };
        if self.scoring != scoring {
            return Err(ValidationError(format!(
                "recognition scoring does not match embedding model {}",
                self.embedding.id
            )));
        }
        self.rules().validate()?;
        if self.policy.minimum_examples < minimum_examples {
            return Err(ValidationError(format!(
                "embedding model {} requires at least {minimum_examples} independent references",
                self.embedding.id
            )));
        }
        Ok(())
    }
    pub(crate) fn rules(&self) -> PinnedRules<'_> {
        PinnedRules {
            policy: &self.policy,
            scoring: self.scoring,
            single_candidate_minimum_score: self.single_candidate_minimum_score,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnalysisRecipe {
    pub asr: AnalysisModel,
    pub diarization: AnalysisModel,
    pub embedding: Option<AnalysisModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recognition: Option<RecognitionConfig>,
}
impl AnalysisRecipe {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(recognition) = &self.recognition {
            recognition.validate()?;
            if self.embedding.is_some() {
                return Err(ValidationError(
                    "recognition pins its own embedding model".into(),
                ));
            }
        }
        Ok(())
    }
    fn pinned_embedding(&self) -> Option<&AnalysisModel> {
        self.recognition
            .as_ref()
            .map(|r| &r.embedding)
            .or(self.embedding.as_ref())
    }
}
/// The reference set every comparison of a pinned analysis must share.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReferenceEvidence {
    /// Embedding vector space, which is distinct from the catalog model.
    pub model: String,
    pub revision: String,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisSource {
    pub track: AudioTrack,
    pub sha256: String,
    pub transcription: Option<String>,
    pub diarization: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingAnalysis {
    pub version: u32,
    pub id: String,
    pub recording_id: String,
    pub status: String,
    pub stage: String,
    pub asr: AnalysisModel,
    pub diarization: AnalysisModel,
    pub embedding: Option<AnalysisModel>,
    pub matching_policy: Option<MatchPolicy>,
    /// Present only for a plan that opted in; `embedding` and `matching_policy` mirror it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recognition: Option<RecognitionConfig>,
    /// Saved before the first pinned comparison.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_evidence: Option<ReferenceEvidence>,
    pub sources: Vec<AnalysisSource>,
    pub publication_group: PublicationGroup,
    pub candidates: Vec<EnrollmentCandidate>,
    pub suggestions: BTreeMap<String, String>,
    pub failures: Vec<String>,
    pub updated_at: String,
}
impl MeetingAnalysis {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.version != 1
            || Uuid::parse_str(&self.id).is_err()
            || self.recording_id.is_empty()
            || self.sources.is_empty()
            || self
                .sources
                .iter()
                .any(|s| s.track.recording_id != self.recording_id || s.sha256.len() != 64)
            || !["running", "completed", "failed", "interrupted"].contains(&self.status.as_str())
        {
            return Err(ValidationError("invalid meeting analysis plan".into()));
        }
        if let Some(p) = &self.matching_policy {
            p.validate()?;
            if self.embedding.is_none() {
                return Err(ValidationError(
                    "matching requires a pinned embedding model".into(),
                ));
            }
        }
        if self.reference_evidence.as_ref().is_some_and(|evidence| {
            self.recognition.is_none()
                || evidence.model.is_empty()
                || evidence.revision.is_empty()
                || evidence.sha256.len() != 64
        }) {
            return Err(ValidationError("invalid saved reference evidence".into()));
        }
        if let Some(recognition) = &self.recognition {
            recognition.validate()?;
            if self.embedding.as_ref() != Some(&recognition.embedding)
                || self.matching_policy.as_ref() != Some(&recognition.policy)
            {
                return Err(ValidationError(
                    "analysis differs from its pinned recognition configuration".into(),
                ));
            }
        }
        Ok(())
    }
}
#[derive(Debug, Clone)]
pub struct AnalyzeMeetingInput {
    pub recording_id: String,
    pub matching_policy: Option<MatchPolicy>,
    pub new_run: bool,
}
#[async_trait]
pub trait MeetingAnalysisWrites: Send + Sync {
    async fn replace_analysis(
        &self,
        expected: Option<&MeetingAnalysis>,
        next: &MeetingAnalysis,
    ) -> Result<bool, PersistenceError>;
}
operation_error!(ShowMeetingAnalysisError,sources{Persistence:PersistenceError=>"persistence",Invalid:ValidationError=>"invalid_input"},values{NotFound=>"not_found"});
#[derive(Debug, thiserror::Error)]
pub enum AnalyzeMeetingError {
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Capability(#[from] CapabilityError),
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Processing(#[from] ProcessingError),
    #[error("recording not found: {0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("recording {} analysis needs attention",.0.recording_id)]
    Incomplete(Box<MeetingAnalysis>),
}
impl AnalyzeMeetingError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Persistence(_) => "persistence",
            Self::Capability(_) => "model",
            Self::Processing(_) => "processing",
            Self::Invalid(_) => "invalid_input",
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            Self::Incomplete(_) => "incomplete",
        }
    }
    pub fn retained(&self) -> Option<Value> {
        if let Self::Incomplete(plan) = self {
            Some(json!({"analysis":plan}))
        } else {
            None
        }
    }
}
pub struct MeetingAnalysisService {
    queries: Arc<dyn LibraryQueries>,
    writes: Arc<dyn MeetingAnalysisWrites>,
    processing: Arc<ProcessingService>,
    speakers: Arc<SpeakerService>,
    models: Arc<dyn LocalModels>,
    identity: Arc<dyn AudioFileIdentityReader>,
    ownership: Arc<dyn ProcessingOwnership>,
}
impl MeetingAnalysisService {
    pub fn new(
        queries: Arc<dyn LibraryQueries>,
        writes: Arc<dyn MeetingAnalysisWrites>,
        processing: Arc<ProcessingService>,
        speakers: Arc<SpeakerService>,
        models: Arc<dyn LocalModels>,
        identity: Arc<dyn AudioFileIdentityReader>,
        ownership: Arc<dyn ProcessingOwnership>,
    ) -> Self {
        Self {
            queries,
            writes,
            processing,
            speakers,
            models,
            identity,
            ownership,
        }
    }
    pub async fn show(
        &self,
        id: &str,
    ) -> Result<Option<MeetingAnalysis>, ShowMeetingAnalysisError> {
        let d = self
            .queries
            .detail(id)
            .await?
            .ok_or_else(|| ShowMeetingAnalysisError::NotFound(id.into()))?;
        Ok(read_plan(&d.recording)?)
    }
    pub async fn analyze(
        &self,
        input: AnalyzeMeetingInput,
    ) -> Result<MeetingAnalysis, AnalyzeMeetingError> {
        self.analyze_pinned(input, None).await
    }
    pub(crate) async fn prepare_recipe(
        &self,
        recognition: Option<RecognitionConfig>,
    ) -> Result<AnalysisRecipe, AnalyzeMeetingError> {
        if let Some(config) = &recognition {
            config.validate()?;
            if self.pin(&config.embedding.id, "embedding").await? != config.embedding {
                return Err(AnalyzeMeetingError::Conflict(
                    "embedding model differs from the recognition configuration".into(),
                ));
            }
        }
        let selected = self.models.selection().await?;
        Ok(AnalysisRecipe {
            asr: self.pin(selected.meeting_asr_id(), "asr").await?,
            diarization: self.pin(&selected.diarization, "diarization").await?,
            embedding: None,
            recognition,
        })
    }
    pub(crate) async fn analyze_pinned(
        &self,
        input: AnalyzeMeetingInput,
        recipe: Option<AnalysisRecipe>,
    ) -> Result<MeetingAnalysis, AnalyzeMeetingError> {
        let driver = Self::new(
            self.queries.clone(),
            self.writes.clone(),
            self.processing.clone(),
            self.speakers.clone(),
            self.models.clone(),
            self.identity.clone(),
            self.ownership.clone(),
        );
        tokio::spawn(async move { driver.drive(input, recipe, None).await })
            .await
            .map_err(CapabilityError::new)?
    }
    /// Replaces the unfinished analysis `expected_analysis_id` with a new one
    /// under the same recipe. The caller owns the meeting's finalization.
    pub(crate) async fn restart_pinned(
        &self,
        recording_id: String,
        recipe: AnalysisRecipe,
        expected_analysis_id: String,
    ) -> Result<MeetingAnalysis, AnalyzeMeetingError> {
        let driver = Self::new(
            self.queries.clone(),
            self.writes.clone(),
            self.processing.clone(),
            self.speakers.clone(),
            self.models.clone(),
            self.identity.clone(),
            self.ownership.clone(),
        );
        let input = AnalyzeMeetingInput {
            recording_id,
            matching_policy: None,
            new_run: true,
        };
        tokio::spawn(async move {
            driver
                .drive(input, Some(recipe), Some(expected_analysis_id))
                .await
        })
        .await
        .map_err(CapabilityError::new)?
    }
    /// Everything a restart needs to be true before it may write anything.
    async fn check_restart(
        &self,
        detail: &RecordingDetail,
        prior: Option<&MeetingAnalysis>,
        recipe: &AnalysisRecipe,
        expected_analysis_id: &str,
    ) -> Result<(), AnalyzeMeetingError> {
        let conflict = |message: &str| Err(AnalyzeMeetingError::Conflict(message.into()));
        let Some(prior) = prior.filter(|p| p.id == expected_analysis_id) else {
            return conflict("the saved analysis changed; reload before restarting recognition");
        };
        if prior.status == "completed" {
            return conflict("this analysis already completed; there is nothing to restart");
        }
        if recipe.recognition.is_none()
            || prior.recognition != recipe.recognition
            || prior.asr != recipe.asr
            || prior.diarization != recipe.diarization
        {
            return conflict(
                "the saved analysis was not made with this meeting's recognition plan",
            );
        }
        if detail
            .runs
            .iter()
            .any(|r| r.status == "running" && r.configuration["meeting_analysis_id"] == prior.id)
        {
            return conflict("a job of this analysis is unfinished; recover it before restarting");
        }
        let tracks: Vec<_> = detail
            .tracks
            .iter()
            .filter(|track| track.kind != TrackKind::Playback)
            .collect();
        if tracks.len() != prior.sources.len() {
            return conflict("the recording's sources changed since this analysis");
        }
        for source in &prior.sources {
            let Some(track) = tracks.iter().find(|t| t.id == source.track.id) else {
                return conflict("the recording's sources changed since this analysis");
            };
            if !track.available
                || json!(track) != json!(source.track)
                || self.check_source(track).await? != source.sha256
            {
                return conflict("the recording's sources changed since this analysis");
            }
        }
        for (model, category) in [
            (Some(&prior.asr), "asr"),
            (Some(&prior.diarization), "diarization"),
            (prior.embedding.as_ref(), "embedding"),
        ] {
            if let Some(model) = model
                && self.pin(&model.id, category).await? != *model
            {
                return conflict("a model pinned by this meeting changed; restore it to restart");
            }
        }
        Ok(())
    }
    async fn save(
        &self,
        prior: Option<&MeetingAnalysis>,
        next: &mut MeetingAnalysis,
    ) -> Result<(), AnalyzeMeetingError> {
        next.updated_at = now();
        next.validate()?;
        if !self.writes.replace_analysis(prior, next).await? {
            return Err(AnalyzeMeetingError::Conflict(
                "analysis changed; reload before continuing".into(),
            ));
        }
        Ok(())
    }
    async fn pin(&self, id: &str, category: &str) -> Result<AnalysisModel, AnalyzeMeetingError> {
        let info = self.models.readiness(id).await?;
        if (category == "embedding" && info.detail["provides_voice_embeddings"] != true)
            || (category != "embedding" && info.category != category)
        {
            return Err(ValidationError(format!("model {id} is not a {category} model")).into());
        }
        if !info.installed || !info.verified {
            return Err(CapabilityError::message(format!(
                "model {id} must be installed and verified explicitly"
            ))
            .into());
        }
        Ok(AnalysisModel {
            id: info.id,
            revision: info.revision,
        })
    }
    async fn drive(
        &self,
        input: AnalyzeMeetingInput,
        recipe: Option<AnalysisRecipe>,
        restart_of: Option<String>,
    ) -> Result<MeetingAnalysis, AnalyzeMeetingError> {
        if let Some(p) = &input.matching_policy {
            p.validate()?;
        }
        let key = stable_id("meeting-analysis-controller", &input.recording_id);
        let _owner = self.ownership.try_acquire(&key).await?.ok_or_else(|| {
            AnalyzeMeetingError::Conflict("another process is analyzing this recording".into())
        })?;
        let d = self
            .queries
            .detail(&input.recording_id)
            .await?
            .ok_or_else(|| AnalyzeMeetingError::NotFound(input.recording_id.clone()))?;
        let prior = read_plan(&d.recording)?;
        if let (Some(expected), Some(recipe)) = (&restart_of, &recipe) {
            self.check_restart(&d, prior.as_ref(), recipe, expected)
                .await?;
        }
        let mut plan = if let Some(plan) = prior.as_ref().filter(|_| !input.new_run) {
            if input
                .matching_policy
                .as_ref()
                .is_some_and(|p| json!(p) != json!(plan.matching_policy))
            {
                return Err(AnalyzeMeetingError::Conflict(
                    "the saved analysis has a pinned policy; use --new-run for a different policy"
                        .into(),
                ));
            }
            if recipe.as_ref().is_some_and(|r| {
                r.asr != plan.asr
                    || r.diarization != plan.diarization
                    || r.pinned_embedding() != plan.embedding.as_ref()
                    || r.recognition != plan.recognition
            }) {
                return Err(AnalyzeMeetingError::Conflict("saved analysis differs from the after-stop recipe; inspect it before continuing".into()));
            }
            plan.clone()
        } else {
            let after_stop = recipe.is_some();
            let recipe = if let Some(recipe) = recipe {
                recipe
            } else {
                let selected = self.models.selection().await?;
                AnalysisRecipe {
                    asr: self.pin(selected.meeting_asr_id(), "asr").await?,
                    diarization: self.pin(&selected.diarization, "diarization").await?,
                    embedding: if input.matching_policy.is_some() {
                        Some(self.pin(&selected.embedding, "embedding").await?)
                    } else {
                        None
                    },
                    recognition: None,
                }
            };
            recipe.validate()?;
            let embedding = recipe.pinned_embedding().cloned();
            let AnalysisRecipe {
                asr,
                diarization,
                recognition,
                ..
            } = recipe;
            let matching_policy = recognition
                .as_ref()
                .map(|r| r.policy.clone())
                .or(input.matching_policy);
            let finalization = &d.recording.metadata["meeting_finalization"];
            let mut sources = vec![];
            for track in d.tracks.iter().filter(|t| t.kind != TrackKind::Playback) {
                if !track.available {
                    return Err(AnalyzeMeetingError::Conflict(format!(
                        "authoritative source {} is unavailable; retained results remain unchanged",
                        track.id
                    )));
                }
                let hash = self.check_source(track).await?;
                // A standalone analysis can reuse verified Current. The after-Stop
                // continuation can also reuse the exact source receipts of its own finalization.
                let transcription = d
                    .runs
                    .iter()
                    .rev()
                    .find(|r| {
                        r.status == "completed"
                            && r.kind == "transcription"
                            && r.model == asr.id
                            && r.model_revision == asr.revision
                            && covers_full_source(r, &d.runs)
                            && r.configuration["track"] == json!(track)
                            && r.result["metrics"]["source_sha256"] == hash
                            && (d.segments.iter().any(|s| s.run_id == r.id)
                                || (after_stop
                                    && finalization["status"] == "completed"
                                    && r.configuration["meeting_finalization_id"]
                                        == finalization["id"]
                                    && finalization["completed"].as_array().is_some_and(
                                        |sources| {
                                            sources.iter().any(|source| {
                                                source["track_id"] == track.id
                                                    && source["run_id"] == r.id
                                            })
                                        },
                                    )))
                    })
                    .map(|r| r.id.clone());
                sources.push(AnalysisSource {
                    track: track.clone(),
                    sha256: hash,
                    transcription,
                    diarization: None,
                });
            }
            if sources.is_empty() {
                return Err(
                    ValidationError("no authoritative audio sources to analyze".into()).into(),
                );
            }
            if sources.iter().any(|source| source.transcription.is_none()) {
                for source in &mut sources {
                    source.transcription = None;
                }
            }
            if sources.iter().any(|source| source.transcription.is_none())
                && self.processing.has_candidate(&d.recording.id).await?
            {
                return Err(AnalyzeMeetingError::Conflict(
                    "recording already has a transcript candidate; resume its workflow or discard it explicitly".into(),
                ));
            }
            if let Some(replaced) = prior.as_ref().filter(|_| restart_of.is_some()) {
                for source in &mut sources {
                    source.diarization = reusable_diarization(&d, replaced, source);
                }
            }
            let id = new_id();
            let publication_group = PublicationGroup {
                id: id.clone(),
                track_ids: sources
                    .iter()
                    .filter(|s| s.transcription.is_none())
                    .map(|s| s.track.id.clone())
                    .collect(),
            };
            MeetingAnalysis {
                version: 1,
                id,
                recording_id: input.recording_id,
                status: "running".into(),
                stage: "transcribing".into(),
                asr,
                diarization,
                embedding,
                matching_policy,
                recognition,
                reference_evidence: None,
                sources,
                publication_group,
                candidates: vec![],
                suggestions: BTreeMap::new(),
                failures: vec![],
                updated_at: now(),
            }
        };
        if plan.sources.len()
            != d.tracks
                .iter()
                .filter(|track| track.kind != TrackKind::Playback)
                .count()
            || d.recording.metadata["meeting_finalization"]["track_ids"]
                .as_array()
                .is_some_and(|expected| {
                    expected
                        .iter()
                        .any(|id| !plan.sources.iter().any(|source| *id == source.track.id))
                })
        {
            return Err(AnalyzeMeetingError::Conflict(
                "planned source inventory is incomplete or changed".into(),
            ));
        }
        // Recheck the exact sources even for a completed/idempotent request.
        for source in &plan.sources {
            let current = d
                .tracks
                .iter()
                .find(|t| t.id == source.track.id)
                .ok_or_else(|| AnalyzeMeetingError::Conflict("saved source was removed".into()))?;
            if !current.available
                || json!(current) != json!(source.track)
                || self.check_source(current).await? != source.sha256
            {
                return Err(AnalyzeMeetingError::Conflict(
                    "source identity changed; start a new analysis after inspection".into(),
                ));
            }
        }
        // Validate historical receipts even when no new inference is required.
        for source in &plan.sources {
            for (id, model, kind) in [
                (&source.transcription, &plan.asr, "transcription"),
                (&source.diarization, &plan.diarization, "diarization"),
            ] {
                if let Some(id) = id {
                    if !d.runs.iter().any(|r| {
                        r.id == *id
                            && r.status == "completed"
                            && r.kind == kind
                            && r.model == model.id
                            && r.model_revision == model.revision
                            && r.configuration["track"] == json!(source.track)
                            && (kind != "transcription"
                                || (!plan.publication_group.track_ids.contains(&source.track.id)
                                    || r.configuration["meeting_analysis_id"] == plan.id))
                    }) {
                        return Err(AnalyzeMeetingError::Conflict(
                            "saved analysis result no longer matches its evidence".into(),
                        ));
                    }
                } else if plan.status == "completed" {
                    return Err(AnalyzeMeetingError::Conflict(
                        "completed analysis lacks a source receipt".into(),
                    ));
                }
            }
        }
        let published = self.checkpoint_publication(&plan).await?;
        if plan.status == "completed" && !input.new_run {
            return Ok(plan);
        }
        for (model, category) in [(&plan.asr, "asr"), (&plan.diarization, "diarization")]
            .into_iter()
            .filter(|(_, category)| !published || *category != "asr")
            .chain(plan.embedding.iter().map(|m| (m, "embedding")))
        {
            if self.pin(&model.id, category).await?.revision != model.revision {
                return Err(AnalyzeMeetingError::Conflict(
                    "pinned model revision changed; start a new analysis".into(),
                ));
            }
        }
        let before = prior.clone();
        plan.status = "running".into();
        plan.failures.clear();
        self.save(before.as_ref(), &mut plan).await?;
        let work = self.steps(&mut plan).await;
        if let Err(error) = work {
            let prior = plan.clone();
            plan.status = if matches!(
                error,
                AnalyzeMeetingError::Processing(ProcessingError::Cancelled(_))
            ) {
                "interrupted"
            } else {
                "failed"
            }
            .into();
            plan.failures.push(error.to_string());
            self.save(Some(&prior), &mut plan).await?;
            return Err(AnalyzeMeetingError::Incomplete(Box::new(plan)));
        }
        let prior = plan.clone();
        plan.status = "completed".into();
        plan.stage = "completed".into();
        self.save(Some(&prior), &mut plan).await?;
        Ok(plan)
    }
    async fn check_source(&self, track: &AudioTrack) -> Result<String, AnalyzeMeetingError> {
        let identity = self.identity.identify(Path::new(&track.path)).await?;
        if track.size_bytes.is_some_and(|s| s != identity.size_bytes)
            || track
                .modified_unix_ms
                .is_some_and(|m| m != identity.modified_unix_ms)
            || track.provenance["content_sha256"]
                .as_str()
                .is_some_and(|h| h != identity.sha256)
        {
            return Err(AnalyzeMeetingError::Conflict(format!(
                "source {} changed; inspect/relink before processing",
                track.id
            )));
        }
        Ok(identity.sha256)
    }
    async fn checkpoint_publication(
        &self,
        plan: &MeetingAnalysis,
    ) -> Result<bool, ProcessingError> {
        let tracks = &plan.publication_group.track_ids;
        if tracks.is_empty() {
            return Ok(false);
        }
        Ok(self
            .processing
            .checkpoint_publication(
                &plan.recording_id,
                CheckpointWorkflow::Analysis(&plan.id),
                tracks,
                plan.sources
                    .iter()
                    .filter(|source| tracks.contains(&source.track.id))
                    .filter_map(|source| {
                        Some((source.track.id.as_str(), source.transcription.as_deref()?))
                    }),
            )
            .await?
            .is_some())
    }
    /// Compares every candidate with one reference set, and refuses to add to
    /// an earlier attempt's results if that set has changed since.
    async fn compare_pinned(
        &self,
        plan: &mut MeetingAnalysis,
        recognition: &RecognitionConfig,
        model: &AnalysisModel,
    ) -> Result<(), AnalyzeMeetingError> {
        let recording_id = plan.recording_id.clone();
        let domains: BTreeSet<_> = plan
            .sources
            .iter()
            .filter(|source| {
                plan.candidates
                    .iter()
                    .any(|candidate| candidate.track_id == source.track.id)
            })
            .map(|source| capture_domain(&source.track))
            .collect();
        let references = self
            .speakers
            .reference_set()
            .await
            .map_err(CapabilityError::new)?;
        let fingerprint = |space: &str, revision: &str| {
            reference_fingerprint(&references, &recording_id, space, revision, &domains)
        };
        if let Some(evidence) = &plan.reference_evidence {
            if fingerprint(&evidence.model, &evidence.revision)? != evidence.sha256 {
                return Err(evidence_changed(&recording_id));
            }
        } else if !plan.suggestions.is_empty() {
            return Err(evidence_changed(&recording_id));
        }
        for candidate in plan.candidates.clone() {
            let id = suggestion_id(plan, &candidate);
            let input = suggestion_input(plan, &candidate, &recognition.policy);
            let saved = if let Some(evidence) = &plan.reference_evidence {
                let pinned = PinnedReceipt {
                    recognition,
                    fingerprint: &evidence.sha256,
                };
                self.speakers
                    .saved_analysis_suggestion(&input, model, Some(pinned), &id)
                    .await
                    .map_err(CapabilityError::new)?
            } else {
                None
            };
            let receipt = if let Some(saved) = saved {
                saved
            } else {
                let sample = self
                    .speakers
                    .embed_for_analysis(&input, model)
                    .await
                    .map_err(CapabilityError::new)?;
                let space = &sample.embedding.model;
                let revision = &sample.embedding.revision;
                let evidence = if let Some(evidence) = plan.reference_evidence.clone() {
                    if evidence.model != *space || evidence.revision != *revision {
                        return Err(AnalyzeMeetingError::Conflict(
                            "the embedding space changed during analysis; start a new analysis"
                                .into(),
                        ));
                    }
                    evidence
                } else {
                    let evidence = ReferenceEvidence {
                        model: space.clone(),
                        revision: revision.clone(),
                        sha256: fingerprint(space, revision)?,
                    };
                    let prior = plan.clone();
                    plan.reference_evidence = Some(evidence.clone());
                    self.save(Some(&prior), plan).await?;
                    evidence
                };
                let pinned = PinnedReceipt {
                    recognition,
                    fingerprint: &evidence.sha256,
                };
                self.speakers
                    .compare(
                        input,
                        sample,
                        references.clone(),
                        Some(model),
                        Some(pinned),
                        Some(&id),
                    )
                    .await
                    .map_err(CapabilityError::new)?
            };
            let prior = plan.clone();
            plan.suggestions.insert(candidate.id, receipt.id);
            self.save(Some(&prior), plan).await?;
        }
        Ok(())
    }
    async fn steps(&self, plan: &mut MeetingAnalysis) -> Result<(), AnalyzeMeetingError> {
        let prior = plan.clone();
        plan.stage = "transcribing".into();
        self.save(Some(&prior), plan).await?;
        for index in 0..plan.sources.len() {
            let source = &plan.sources[index];
            // A reused Current source is outside this plan's ASR cohort.
            if !plan.publication_group.track_ids.contains(&source.track.id) {
                if source.transcription.is_none() {
                    return Err(AnalyzeMeetingError::Conflict(
                        "saved analysis is missing a reused Current receipt".into(),
                    ));
                }
                continue;
            }
            if self.check_source(&source.track).await? != source.sha256 {
                return Err(AnalyzeMeetingError::Conflict(
                    "source content changed during analysis".into(),
                ));
            }
            let run = self
                .processing
                .run_analysis(
                    analysis_request(plan, source, &plan.asr),
                    &CheckpointAsr {
                        workflow: CheckpointWorkflow::Analysis(&plan.id),
                        revision: &plan.asr.revision,
                        tracks: &plan.publication_group.track_ids,
                        source_sha256: Some(&source.sha256),
                        saved_run_id: source.transcription.as_deref(),
                    },
                )
                .await?;
            let prior = plan.clone();
            plan.sources[index].transcription = Some(run.id);
            self.save(Some(&prior), plan).await?;
        }
        let prior = plan.clone();
        plan.stage = "diarizing".into();
        self.save(Some(&prior), plan).await?;
        for index in 0..plan.sources.len() {
            let source = &plan.sources[index];
            if source.diarization.is_some() {
                continue;
            }
            let detail = self
                .queries
                .detail(&plan.recording_id)
                .await?
                .ok_or_else(|| AnalyzeMeetingError::NotFound(plan.recording_id.clone()))?;
            let correlated = detail.runs.iter().rev().find(|run| {
                run.kind == "diarization"
                    && run.model == plan.diarization.id
                    && run.model_revision == plan.diarization.revision
                    && run.configuration["meeting_analysis_id"] == plan.id
                    && run.configuration["track"] == json!(source.track)
            });
            let transcription = source.transcription.as_deref().ok_or_else(|| {
                AnalyzeMeetingError::Conflict(
                    "diarization requires a source transcript receipt".into(),
                )
            })?;
            let run_id = if let Some(run) = correlated.filter(|run| run.status == "completed") {
                run.id.clone()
            } else {
                if self.check_source(&source.track).await? != source.sha256 {
                    return Err(AnalyzeMeetingError::Conflict(
                        "source content changed during analysis".into(),
                    ));
                }
                self.processing
                    .run_analysis_diarization(
                        analysis_request(plan, source, &plan.diarization),
                        &plan.id,
                        &plan.diarization.revision,
                        transcription,
                        correlated,
                    )
                    .await?
                    .id
            };
            let prior = plan.clone();
            plan.sources[index].diarization = Some(run_id);
            self.save(Some(&prior), plan).await?;
        }
        self.checkpoint_publication(plan).await?;
        let prior = plan.clone();
        plan.stage = "preparing_speakers".into();
        self.save(Some(&prior), plan).await?;
        let runs: Vec<_> = plan
            .sources
            .iter()
            .filter_map(|s| s.diarization.clone())
            .collect();
        let candidates = self
            .speakers
            .candidates_for_analysis(&plan.recording_id, &runs)
            .await
            .map_err(CapabilityError::new)?;
        let prior = plan.clone();
        plan.candidates = candidates;
        plan.stage = "comparing_speakers".into();
        self.save(Some(&prior), plan).await?;
        if let (Some(policy), Some(model)) = (&plan.matching_policy, &plan.embedding) {
            let policy = policy.clone();
            let model = model.clone();
            if let Some(recognition) = plan.recognition.clone() {
                self.compare_pinned(plan, &recognition, &model).await?;
            } else {
                for candidate in plan.candidates.clone() {
                    let id = suggestion_id(plan, &candidate);
                    let input = suggestion_input(plan, &candidate, &policy);
                    let saved = self
                        .speakers
                        .saved_analysis_suggestion(&input, &model, None, &id)
                        .await
                        .map_err(CapabilityError::new)?;
                    let receipt = if let Some(saved) = saved {
                        saved
                    } else {
                        let sample = self
                            .speakers
                            .embed_for_analysis(&input, &model)
                            .await
                            .map_err(CapabilityError::new)?;
                        let references = self
                            .speakers
                            .reference_set()
                            .await
                            .map_err(CapabilityError::new)?;
                        self.speakers
                            .compare(input, sample, references, Some(&model), None, Some(&id))
                            .await
                            .map_err(CapabilityError::new)?
                    };
                    let prior = plan.clone();
                    plan.suggestions.insert(candidate.id, receipt.id);
                    self.save(Some(&prior), plan).await?;
                }
            }
        }
        self.checkpoint_publication(plan).await?;
        Ok(())
    }
}
/// A speaker run of the replaced analysis that still describes this source and
/// transcript, including one whose checkpoint was lost.
fn reusable_diarization(
    detail: &RecordingDetail,
    replaced: &MeetingAnalysis,
    source: &AnalysisSource,
) -> Option<String> {
    let transcription = source.transcription.as_ref()?;
    let saved = replaced
        .sources
        .iter()
        .find(|old| old.track.id == source.track.id)?
        .diarization
        .as_ref();
    detail
        .runs
        .iter()
        .rev()
        .find(|run| {
            saved.map_or(
                run.configuration["meeting_analysis_id"] == replaced.id,
                |id| run.id == *id,
            ) && run.status == "completed"
                && run.kind == "diarization"
                && run.model == replaced.diarization.id
                && run.model_revision == replaced.diarization.revision
                && run.configuration["track"] == json!(source.track)
                && run.configuration["attribution_transcription_run_id"] == json!(transcription)
        })
        .map(|run| run.id.clone())
}
fn suggestion_id(plan: &MeetingAnalysis, candidate: &EnrollmentCandidate) -> String {
    stable_id(
        "analysis-suggestion",
        &format!("{}:{}", plan.id, candidate.id),
    )
}
fn suggestion_input(
    plan: &MeetingAnalysis,
    candidate: &EnrollmentCandidate,
    policy: &MatchPolicy,
) -> SuggestSpeakerInput {
    SuggestSpeakerInput {
        recording_id: plan.recording_id.clone(),
        track_id: candidate.track_id.clone(),
        start_ms: candidate.local_start_ms,
        end_ms: candidate.local_end_ms,
        policy: policy.clone(),
    }
}
fn evidence_changed(recording_id: &str) -> AnalyzeMeetingError {
    AnalyzeMeetingError::Conflict(format!(
        "verified voice references changed since this analysis started comparing; its saved suggestions are unchanged. Start a new analysis of recording {recording_id} to compare with the current references"
    ))
}
fn analysis_request(
    plan: &MeetingAnalysis,
    source: &AnalysisSource,
    model: &AnalysisModel,
) -> RunProcessingInput {
    RunProcessingInput {
        recording_id: plan.recording_id.clone(),
        track_id: source.track.id.clone(),
        model: model.id.clone(),
        start_ms: 0,
        duration_ms: None,
        word_timestamps: false,
    }
}

fn read_plan(recording: &Recording) -> Result<Option<MeetingAnalysis>, ValidationError> {
    let Some(value) = recording
        .metadata
        .get("meeting_analysis")
        .filter(|v| !v.is_null())
    else {
        return Ok(None);
    };
    let plan: MeetingAnalysis = serde_json::from_value(value.clone())
        .map_err(|e| ValidationError(format!("invalid saved analysis: {e}")))?;
    plan.validate()?;
    if plan.recording_id != recording.id {
        return Err(ValidationError(
            "analysis belongs to another recording".into(),
        ));
    }
    Ok(Some(plan))
}
