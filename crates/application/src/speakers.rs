use super::*;
use crate::audio_locations::{AudioFileIdentity, AudioFileIdentityReader};
use crate::processing::{EmbeddingRequest, VoiceEmbeddings};
use crate::recording_work::{RecordingWorkAdmission, RecordingWorkError, RecordingWorkOwnership};
use jesinia_domain::corrections::{SpeakerOverride, profile_after};
mod enrollment;
mod linked_example;
pub use enrollment::*;
pub use linked_example::*;
mod rematch;
pub use rematch::*;
mod rematch_confirm;
mod rematch_history;
mod rematch_review;
pub use rematch_confirm::*;
use rematch_history::SealedRematch;
pub use rematch_history::*;
pub use rematch_review::*;
mod review_comparison;
pub use review_comparison::*;
mod assign_teach;
mod batch_teach;
mod eligibility;
mod join_teach;
mod queue;
mod queue_execution;
mod queue_runner;
mod suggestion_decision;
pub use assign_teach::*;
pub use batch_teach::*;
pub use eligibility::*;
pub use join_teach::JoinedTurns;
pub use queue::*;
pub use queue_execution::*;
pub use queue_runner::*;
pub use suggestion_decision::{ReviewedCorrectionStore, SuggestionDecisionStore};

pub use jesinia_domain::recognition::REDIMNET2_B2;
use jesinia_domain::recognition::{
    IdentityDecision, MatchPolicy, ReferenceScoring, is_comparable, suggest_pinned,
    suggest_with_scoring,
};
operation_error!(ListSpeakersError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(ListVoiceExamplesError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(ListExampleAudioLinksError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(CreateSpeakerError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{});
operation_error!(RenameSpeakerError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});
operation_error!(DeleteSpeakerError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});
operation_error!(ReadMeError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(MarkMeError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});
operation_error!(ClearMeError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(RemoveVoiceExampleError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});
operation_error!(EnrollSpeakerError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence",Embedding:CapabilityError=>"model",RecordingWork:RecordingWorkError=>"recording_work_ownership"},values{NotFound=>"not_found",ConfirmationRequired=>"confirmation_required",Conflict=>"conflict",RemovalInProgress=>"content_removal_in_progress",Cancelled=>"cancelled"});
operation_error!(RebuildVoiceExampleError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence",Enrollment:EnrollSpeakerError=>"nested"},values{NotFound=>"not_found"});
operation_error!(TeachSpeakerTurnError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence",Enrollment:EnrollSpeakerError=>"nested",Playback:CapabilityError=>"source"},values{Conflict=>"conflict",ConfirmationRequired=>"confirmation_required"});
operation_error!(SuggestSpeakerError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence",Embedding:CapabilityError=>"model"},values{NotFound=>"not_found"});
operation_error!(CorrectSegmentError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found",Conflict=>"conflict"});
operation_error!(UndoCorrectionError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found",Conflict=>"conflict"});
operation_error!(EnrollmentCandidatesError,sources{Persistence:PersistenceError=>"persistence",Embedding:CapabilityError=>"model"},values{NotFound=>"not_found"});
#[derive(Debug, Clone)]
pub struct RenameSpeakerInput {
    pub id: String,
    pub name: String,
}
#[derive(Debug, Clone)]
pub struct SuggestSpeakerInput {
    pub recording_id: String,
    pub track_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub policy: MatchPolicy,
}
pub(crate) struct VoiceSample {
    pub embedding: crate::processing::EmbeddingOutput,
    pub capture_domain: String,
}
/// What a pinned analysis records on each of its receipts.
#[derive(Clone, Copy)]
pub(crate) struct PinnedReceipt<'a> {
    pub recognition: &'a crate::analysis::RecognitionConfig,
    pub fingerprint: &'a str,
}
pub(crate) fn capture_domain(track: &AudioTrack) -> String {
    format!("{:?}", track.kind).to_lowercase()
}
/// Identifies the membership and content of the references that can be compared
/// with a recording, independent of their order. Holds no reference data.
pub(crate) fn reference_fingerprint(
    references: &[VoiceExample],
    recording_id: &str,
    model: &str,
    revision: &str,
    domains: &std::collections::BTreeSet<String>,
) -> Result<String, ValidationError> {
    use sha2::{Digest, Sha256};

    let mut relevant: Vec<_> = references
        .iter()
        .filter(|reference| {
            reference.recording_id != recording_id
                && domains
                    .iter()
                    .any(|domain| is_comparable(reference, model, revision, domain))
        })
        .collect();
    relevant.sort_by(|a, b| a.id.cmp(&b.id));
    let evidence = serde_json::to_vec(&("reference-evidence-v1", relevant))
        .map_err(|e| ValidationError(e.to_string()))?;
    Ok(format!("{:x}", Sha256::digest(evidence)))
}
#[derive(Debug, Clone)]
pub struct CorrectSegmentInput {
    pub segment_id: String,
    pub profile_id: Option<String>,
    pub text: Option<String>,
    pub action: String,
}
/// How much verified evidence one person has. Holds no reference data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceExampleCount {
    pub profile_id: String,
    pub examples: usize,
    /// Distinct recordings the examples came from.
    pub recordings: usize,
}
#[async_trait]
pub trait SpeakerQueries: Send + Sync {
    /// One entry for each person who has at least one example.
    async fn example_counts(&self) -> Result<Vec<VoiceExampleCount>, PersistenceError>;
    async fn profiles(&self) -> Result<Vec<SpeakerProfile>, PersistenceError>;
    async fn examples(&self, profile: Option<&str>) -> Result<Vec<VoiceExample>, PersistenceError>;
    /// Lightweight saved-example audio spans and active contributor segment IDs
    /// for one recording, without loading or decoding vectors.
    async fn example_audio_links(
        &self,
        recording_id: &str,
    ) -> Result<Vec<ExampleAudioLink>, PersistenceError>;
    /// The profile the library's owner marked as themselves, if any.
    async fn me(&self) -> Result<Option<String>, PersistenceError>;
    async fn segment(&self, id: &str) -> Result<Option<TranscriptSegment>, PersistenceError>;
    async fn corrections(&self, segment_id: &str) -> Result<Vec<Correction>, PersistenceError>;
    async fn suggestions(
        &self,
        recording_id: Option<&str>,
    ) -> Result<Vec<SpeakerSuggestion>, PersistenceError>;
    async fn suggestion(&self, id: &str) -> Result<Option<SpeakerSuggestion>, PersistenceError>;
}
#[async_trait]
pub trait SpeakerWrites: Send + Sync {
    async fn save_suggestion(&self, suggestion: &SpeakerSuggestion)
    -> Result<(), PersistenceError>;
    async fn create_profile(&self, profile: &SpeakerProfile) -> Result<(), PersistenceError>;
    /// Makes this existing profile the only Me. False when it does not exist.
    async fn mark_me(&self, profile_id: &str) -> Result<bool, PersistenceError>;
    /// Clears Me only while it is still this profile.
    async fn clear_me(&self, profile_id: &str) -> Result<(), PersistenceError>;
    async fn rename_profile(&self, id: &str, name: &str) -> Result<bool, PersistenceError>;
    async fn delete_profile(&self, id: &str) -> Result<bool, PersistenceError>;
    async fn enroll(&self, example: &VoiceExample) -> Result<(), PersistenceError>;
    async fn remove_example(&self, id: &str) -> Result<bool, PersistenceError>;
    /// Appends at the expected revision and, in the same write, retires examples
    /// taught from this turn for anyone but `attributed`. False saves nothing.
    async fn correct(
        &self,
        correction: &Correction,
        expected_revision: usize,
        attributed: Option<&str>,
    ) -> Result<bool, PersistenceError>;
}
/// Presentation/CLI projection deliberately excludes biometric vector contents.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceExampleSummary {
    pub id: String,
    pub profile_id: String,
    pub recording_id: String,
    pub track_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub model: String,
    pub revision: String,
    pub capture_domain: String,
    pub verified_at: String,
    pub vector_dimensions: usize,
}
impl From<VoiceExample> for VoiceExampleSummary {
    fn from(e: VoiceExample) -> Self {
        Self {
            id: e.id,
            profile_id: e.profile_id,
            recording_id: e.recording_id,
            track_id: e.track_id,
            start_ms: e.start_ms,
            end_ms: e.end_ms,
            model: e.model,
            revision: e.revision,
            capture_domain: e.capture_domain,
            verified_at: e.verified_at,
            vector_dimensions: e.vector.len(),
        }
    }
}
#[derive(Clone)]
pub struct SpeakerService {
    queries: Arc<dyn SpeakerQueries>,
    writes: Arc<dyn SpeakerWrites>,
    library: Arc<dyn LibraryQueries>,
    engine: Arc<dyn VoiceEmbeddings>,
    models: Arc<dyn LocalModels>,
    enrollment: Arc<dyn enrollment::EnrollmentWriter>,
    suggestions: Arc<dyn suggestion_decision::SuggestionWriter>,
    assignments: Arc<dyn assign_teach::AssignmentWriter>,
    joins: Arc<dyn linked_example::JoinedWriter>,
    source_files: Arc<dyn AudioFileIdentityReader>,
    admission: RecordingWorkAdmission,
}
impl SpeakerService {
    // Entry composes every port explicitly.
    #[allow(clippy::too_many_arguments)]
    pub fn new<E>(
        queries: Arc<dyn SpeakerQueries>,
        writes: Arc<dyn SpeakerWrites>,
        library: Arc<dyn LibraryQueries>,
        engine: Arc<dyn VoiceEmbeddings>,
        models: Arc<dyn LocalModels>,
        enrollment: Arc<E>,
        ownership: Arc<dyn RecordingWorkOwnership>,
        source_files: Arc<dyn AudioFileIdentityReader>,
    ) -> Self
    where
        E: enrollment::EnrollmentTransactions
            + enrollment::RecordingEnrollmentStore<E::Unit>
            + SuggestionDecisionStore<E::Unit>
            + ReviewedCorrectionStore<E::Unit>
            + 'static,
    {
        let admission = RecordingWorkAdmission::new(ownership, enrollment.clone());
        Self {
            queries,
            writes,
            library,
            engine,
            models,
            suggestions: enrollment.clone(),
            assignments: enrollment.clone(),
            joins: enrollment.clone(),
            enrollment,
            source_files,
            admission,
        }
    }
    pub async fn profiles(&self) -> Result<Vec<SpeakerProfile>, ListSpeakersError> {
        Ok(self.queries.profiles().await?)
    }
    pub async fn examples(
        &self,
        id: Option<&str>,
    ) -> Result<Vec<VoiceExampleSummary>, ListVoiceExamplesError> {
        Ok(self
            .queries
            .examples(id)
            .await?
            .into_iter()
            .map(VoiceExampleSummary::from)
            .collect())
    }
    /// Lightweight saved-example audio spans and active contributor segment IDs
    /// for one recording. Read again after corrections to refresh eligibility.
    pub async fn example_audio_links(
        &self,
        recording_id: &str,
    ) -> Result<Vec<ExampleAudioLink>, ListExampleAudioLinksError> {
        Ok(self.queries.example_audio_links(recording_id).await?)
    }
    /// Counts everyone's examples without reading any voice vector.
    pub async fn example_counts(&self) -> Result<Vec<VoiceExampleCount>, ListVoiceExamplesError> {
        Ok(self.queries.example_counts().await?)
    }
    pub async fn create(&self, name: &str) -> Result<SpeakerProfile, CreateSpeakerError> {
        Recording::validate_title(name)?;
        let p = SpeakerProfile {
            id: new_id(),
            name: name.into(),
            created_at: now(),
        };
        self.writes.create_profile(&p).await?;
        Ok(p)
    }
    pub async fn rename(&self, input: RenameSpeakerInput) -> Result<(), RenameSpeakerError> {
        let id = input.id.as_str();
        let name = input.name.as_str();
        Recording::validate_title(name)?;
        if !self.writes.rename_profile(id, name).await? {
            return Err(RenameSpeakerError::NotFound(id.into()));
        }
        Ok(())
    }
    pub async fn delete(&self, id: &str) -> Result<(), DeleteSpeakerError> {
        if !self.writes.delete_profile(id).await? {
            return Err(DeleteSpeakerError::NotFound(id.into()));
        }
        Ok(())
    }
    /// Me is a label the user chose. Recognition, enrollment and attribution
    /// do not read it.
    pub async fn me(&self) -> Result<Option<String>, ReadMeError> {
        Ok(self.queries.me().await?)
    }
    pub async fn mark_me(&self, id: &str) -> Result<(), MarkMeError> {
        if !self.writes.mark_me(id).await? {
            return Err(MarkMeError::NotFound(id.into()));
        }
        Ok(())
    }
    pub async fn clear_me(&self, id: &str) -> Result<(), ClearMeError> {
        Ok(self.writes.clear_me(id).await?)
    }
    pub async fn remove_example(&self, id: &str) -> Result<(), RemoveVoiceExampleError> {
        if !self.writes.remove_example(id).await? {
            return Err(RemoveVoiceExampleError::NotFound(id.into()));
        }
        Ok(())
    }
    pub async fn suggest(
        &self,
        input: SuggestSpeakerInput,
    ) -> Result<SpeakerSuggestion, SuggestSpeakerError> {
        let sample = self.embed_interval(&input, None).await?;
        let references = self.queries.examples(None).await?;
        self.compare(input, sample, references, None, None, None)
            .await
    }
    /// The receipt already saved under `id`, only when it came from exactly
    /// this interval, model, rules and reference evidence.
    pub(crate) async fn saved_analysis_suggestion(
        &self,
        input: &SuggestSpeakerInput,
        model: &crate::analysis::AnalysisModel,
        pinned: Option<PinnedReceipt<'_>>,
        id: &str,
    ) -> Result<Option<SpeakerSuggestion>, SuggestSpeakerError> {
        let Some(existing) = self.queries.suggestion(id).await? else {
            return Ok(None);
        };
        if existing.recording_id == input.recording_id
            && existing.track_id == input.track_id
            && existing.start_ms == input.start_ms
            && existing.end_ms == input.end_ms
            && existing.source_model.as_ref() == Some(model)
            && existing.policy == input.policy
            && existing.recognition.as_ref() == pinned.map(|p| p.recognition)
            && existing.reference_fingerprint.as_deref() == pinned.map(|p| p.fingerprint)
        {
            return Ok(Some(existing));
        }
        Err(ValidationError("saved suggestion does not match analysis evidence".into()).into())
    }
    pub(crate) async fn embed_for_analysis(
        &self,
        input: &SuggestSpeakerInput,
        model: &crate::analysis::AnalysisModel,
    ) -> Result<VoiceSample, SuggestSpeakerError> {
        if self.models.readiness(&model.id).await?.revision != model.revision {
            return Err(ValidationError("analysis embedding model revision changed".into()).into());
        }
        self.embed_interval(input, Some(model)).await
    }
    /// Every verified reference, read once so a caller can compare several
    /// samples against the same set.
    pub(crate) async fn reference_set(&self) -> Result<Vec<VoiceExample>, SuggestSpeakerError> {
        Ok(self.queries.examples(None).await?)
    }
    async fn embed_interval(
        &self,
        input: &SuggestSpeakerInput,
        model: Option<&crate::analysis::AnalysisModel>,
    ) -> Result<VoiceSample, SuggestSpeakerError> {
        let recording_id = input.recording_id.as_str();
        let track_id = input.track_id.as_str();
        let start_ms = input.start_ms;
        let end_ms = input.end_ms;
        input.policy.validate()?;
        if start_ms < 0 || end_ms - start_ms < 3000 || end_ms - start_ms > 30_000 {
            return Err(
                ValidationError("suggestion needs a 3–30 second clean sample".into()).into(),
            );
        }
        let d = self
            .library
            .detail(recording_id)
            .await?
            .ok_or_else(|| SuggestSpeakerError::NotFound(recording_id.into()))?;
        let t = d
            .tracks
            .iter()
            .find(|t| t.id == track_id)
            .ok_or_else(|| SuggestSpeakerError::NotFound(track_id.into()))?;
        let embedding = self
            .engine
            .embed(&EmbeddingRequest {
                track: t.clone(),
                start_ms,
                end_ms,
                model: if let Some(model) = model {
                    model.id.clone()
                } else {
                    self.models.selection().await?.embedding
                },
                yields_to_dictation: model.is_some(),
            })
            .await?;
        Ok(VoiceSample {
            embedding,
            capture_domain: capture_domain(t),
        })
    }
    pub(crate) async fn compare(
        &self,
        input: SuggestSpeakerInput,
        sample: VoiceSample,
        mut examples: Vec<VoiceExample>,
        model: Option<&crate::analysis::AnalysisModel>,
        pinned: Option<PinnedReceipt<'_>>,
        id: Option<&str>,
    ) -> Result<SpeakerSuggestion, SuggestSpeakerError> {
        let VoiceSample {
            embedding: e,
            capture_domain: domain,
        } = sample;
        let SuggestSpeakerInput {
            recording_id,
            track_id,
            start_ms,
            end_ms,
            policy,
        } = input;
        let recognition = pinned.map(|p| p.recognition);
        let scoring = recognition.map_or(
            if e.model == REDIMNET2_B2 {
                ReferenceScoring::StrongestIndependent
            } else {
                ReferenceScoring::Mean
            },
            |r| r.scoring,
        );
        // A pinned plan never compares a recording with itself.
        if recognition.is_some() || scoring == ReferenceScoring::StrongestIndependent {
            examples.retain(|reference| reference.recording_id != recording_id);
        }
        let decision = if let Some(recognition) = recognition {
            suggest_pinned(
                &e.vector,
                &e.model,
                &e.revision,
                &domain,
                &examples,
                recognition.rules(),
            )?
        } else {
            suggest_with_scoring(
                &e.vector,
                &e.model,
                &e.revision,
                &domain,
                &examples,
                &policy,
                scoring,
            )?
        };
        let receipt = SpeakerSuggestion {
            id: id.map(str::to_owned).unwrap_or_else(new_id),
            recording_id,
            track_id,
            start_ms,
            end_ms,
            model: e.model,
            revision: e.revision,
            source_model: model.cloned(),
            recognition: recognition.cloned(),
            reference_fingerprint: pinned.map(|p| p.fingerprint.to_owned()),
            policy,
            decision,
            created_at: now(),
            resolutions: vec![],
        };
        self.writes.save_suggestion(&receipt).await?;
        Ok(receipt)
    }
    pub async fn correct(
        &self,
        input: CorrectSegmentInput,
    ) -> Result<Correction, CorrectSegmentError> {
        let segment_id = input.segment_id.as_str();
        let profile_id = input.profile_id;
        let text = input.text;
        let action = input.action.as_str();
        if !["assign", "reject", "unknown", "text"].contains(&action) {
            return Err(ValidationError("unsupported correction action".into()).into());
        }
        if self.queries.segment(segment_id).await?.is_none() {
            return Err(CorrectSegmentError::NotFound(segment_id.into()));
        }
        if let Some(id) = &profile_id
            && !self.queries.profiles().await?.iter().any(|p| p.id == *id)
        {
            return Err(CorrectSegmentError::NotFound(id.clone()));
        }
        let previous = self.queries.corrections(segment_id).await?;
        let current = previous.last();
        let c = Correction {
            id: new_id(),
            segment_id: segment_id.into(),
            profile_id: if action == "text" {
                current.and_then(|c| c.profile_id.clone())
            } else {
                profile_id
            },
            replacement_text: if action == "text" {
                text
            } else {
                current.and_then(|c| c.replacement_text.clone())
            },
            action: action.into(),
            created_at: now(),
            batch: None,
        };
        let attributed = profile_after(&previous, &c);
        if !self
            .writes
            .correct(&c, previous.len(), attributed.as_deref())
            .await?
        {
            return Err(CorrectSegmentError::Conflict(
                "Another correction was saved; reread before applying this change".into(),
            ));
        }
        Ok(c)
    }
    pub async fn undo(&self, segment_id: &str) -> Result<Correction, UndoCorrectionError> {
        let history = self.queries.corrections(segment_id).await?;
        if history.is_empty() {
            return Err(UndoCorrectionError::NotFound(
                "no correction to undo".into(),
            ));
        }
        let c = undo_of(segment_id, &history)
            .ok_or_else(|| UndoCorrectionError::NotFound("no correction to undo".into()))?;
        let attributed = profile_after(&history, &c);
        if !self
            .writes
            .correct(&c, history.len(), attributed.as_deref())
            .await?
        {
            return Err(UndoCorrectionError::Conflict(
                "Correction history changed; reread before undoing".into(),
            ));
        }
        Ok(c)
    }
}

/// The revision that takes back the newest surviving edit, if there is one.
fn undo_of(segment_id: &str, history: &[Correction]) -> Option<Correction> {
    let mut stack = Vec::new();
    for event in history {
        if event.action == "undo" {
            stack.pop();
        } else {
            stack.push(event);
        }
    }
    stack.pop()?;
    let prior = stack.last();
    Some(Correction {
        id: new_id(),
        segment_id: segment_id.into(),
        profile_id: prior.and_then(|x| x.profile_id.clone()),
        replacement_text: prior.and_then(|x| x.replacement_text.clone()),
        action: "undo".into(),
        created_at: now(),
        batch: None,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollmentCandidate {
    pub id: String,
    pub recording_id: String,
    pub run_id: String,
    pub track_id: String,
    pub anonymous_speaker: String,
    pub local_start_ms: i64,
    pub local_end_ms: i64,
    pub note: String,
}
impl SpeakerService {
    pub async fn candidates(
        &self,
        recording_id: &str,
    ) -> Result<Vec<EnrollmentCandidate>, EnrollmentCandidatesError> {
        self.candidates_inner(recording_id, None).await
    }
    pub(crate) async fn candidates_for_analysis(
        &self,
        id: &str,
        runs: &[String],
    ) -> Result<Vec<EnrollmentCandidate>, EnrollmentCandidatesError> {
        self.candidates_inner(id, Some(runs)).await
    }
    async fn candidates_inner(
        &self,
        recording_id: &str,
        run_ids: Option<&[String]>,
    ) -> Result<Vec<EnrollmentCandidate>, EnrollmentCandidatesError> {
        let d = self
            .library
            .detail(recording_id)
            .await?
            .ok_or_else(|| EnrollmentCandidatesError::NotFound(recording_id.into()))?;
        let mut selected =
            std::collections::BTreeMap::<(String, String), EnrollmentCandidate>::new();
        // Candidates feed teaching, so only full-source analysis offers them.
        for (track_id, speaker_run) in crate::current_speaker_runs(&d, run_ids) {
            if !speaker_run.full {
                continue;
            }
            let run = speaker_run.run;
            let Some(track) = d.tracks.iter().find(|t| t.id == track_id && t.available) else {
                continue;
            };
            let Some(offset) = track.meeting_offset_ms() else {
                continue;
            };
            let Some(intervals) = speaker_run.teaching_intervals(track) else {
                continue;
            };
            for (ordinal, i) in intervals.iter().enumerate() {
                if i.end_ms - i.start_ms < 4000 {
                    continue;
                }
                if intervals.iter().any(|j| {
                    j.speaker != i.speaker && j.start_ms < i.end_ms && j.end_ms > i.start_ms
                }) {
                    continue;
                }
                // The interval was checked against the source timeline above.
                let start = i.start_ms - offset + 500;
                let end = (i.end_ms - offset - 500).min(start.saturating_add(20_000));
                if end - start < 3000 {
                    continue;
                }
                let candidate = EnrollmentCandidate {
                    id: stable_id("candidate", &format!("{}:{ordinal}", run.id)),
                    recording_id: recording_id.into(),
                    run_id: run.id.clone(),
                    track_id: track_id.clone(),
                    anonymous_speaker: i.speaker.clone(),
                    local_start_ms: start,
                    local_end_ms: end,
                    note:
                        "Model predicts one nonoverlapping voice; listen before confirming identity"
                            .into(),
                };
                let key = (track_id.clone(), i.speaker.clone());
                let replace = selected
                    .get(&key)
                    .is_none_or(|old| old.local_end_ms - old.local_start_ms < end - start);
                if replace {
                    selected.insert(key, candidate);
                }
            }
        }
        Ok(selected.into_values().take(12).collect())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeakerSuggestion {
    /// Runtime catalog identity is distinct from the embedding vector-space identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_model: Option<crate::analysis::AnalysisModel>,
    /// The pinned rules that produced `decision`; absent for manual comparisons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recognition: Option<crate::analysis::RecognitionConfig>,
    /// The reference set a pinned comparison used; absent for manual comparisons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_fingerprint: Option<String>,
    pub id: String,
    pub recording_id: String,
    pub track_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub model: String,
    pub revision: String,
    pub policy: MatchPolicy,
    pub decision: IdentityDecision,
    pub created_at: String,
    #[serde(default)]
    pub resolutions: Vec<SuggestionResolution>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuggestionResolution {
    pub id: String,
    pub suggestion_id: String,
    pub action: String,
    pub profile_id: Option<String>,
    pub segment_id: Option<String>,
    pub correction_id: Option<String>,
    pub created_at: String,
}
#[derive(Debug, Clone)]
pub struct ResolveSuggestionInput {
    pub id: String,
    pub review_revision: String,
    pub action: String,
    pub segment_id: Option<String>,
    pub profile_id: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeakerSuggestionReview {
    pub review_revision: String,
    pub suggestion: SpeakerSuggestion,
    pub eligible_segments: Vec<TranscriptSegment>,
    #[serde(default)]
    pub outcome: SuggestionOutcome,
}
/// What the latest decision on a comparison means for the transcript now.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SuggestionOutcome {
    /// No decision, or the last one was undone.
    #[default]
    Open,
    Rejected,
    /// The line still shows the person this decision assigned.
    Applied {
        profile_id: String,
        replaced: bool,
        can_undo: bool,
    },
    /// The line's speaker was changed or cleared afterwards.
    Changed {
        profile_id: String,
        speaker: Option<SpeakerOverride>,
        can_undo: bool,
    },
    /// The line is no longer in the current transcript.
    LineGone {
        profile_id: String,
    },
}
fn suggestion_outcome(
    suggestion: &SpeakerSuggestion,
    detail: &RecordingDetail,
) -> SuggestionOutcome {
    let Some(decision) = suggestion
        .resolutions
        .last()
        .filter(|decision| decision.action != "undo")
    else {
        return SuggestionOutcome::Open;
    };
    let (Some(profile_id), Some(segment_id), Some(correction_id)) = (
        decision.profile_id.clone(),
        decision.segment_id.as_deref(),
        decision.correction_id.as_deref(),
    ) else {
        return SuggestionOutcome::Rejected;
    };
    if !detail.segments.iter().any(|segment| {
        segment.id == segment_id && covered_by_suggestion(segment, detail, suggestion)
    }) {
        return SuggestionOutcome::LineGone { profile_id };
    }
    // Undo must not reach past a newer edit. One already undone blocks nothing.
    let can_undo = jesinia_domain::corrections::surviving(segment_id, &detail.corrections)
        .position(|correction| correction.id == correction_id)
        .is_none_or(|newer| newer == 0);
    let speaker = jesinia_domain::corrections::resolve(segment_id, &detail.corrections).speaker;
    if speaker == Some(SpeakerOverride::Profile(profile_id.clone())) {
        SuggestionOutcome::Applied {
            profile_id,
            replaced: decision.action == "replace",
            can_undo,
        }
    } else {
        SuggestionOutcome::Changed {
            profile_id,
            speaker,
            can_undo,
        }
    }
}
operation_error!(ReviewSuggestionError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});
fn suggestion_review_revision(
    suggestion: &SpeakerSuggestion,
    detail: &RecordingDetail,
) -> Result<String, PersistenceError> {
    use sha2::{Digest, Sha256};

    let source = detail
        .tracks
        .iter()
        .find(|track| track.id == suggestion.track_id);
    let segments: Vec<_> = detail
        .segments
        .iter()
        .filter(|segment| segment.track_id.as_ref() == Some(&suggestion.track_id))
        .collect();
    let evidence = serde_json::to_vec(&(
        "suggestion-review-v1",
        suggestion,
        detail.transcript_revision,
        source,
        segments,
        &detail.runs,
        &detail.corrections,
    ))
    .map_err(PersistenceError::new)?;
    Ok(format!("{:x}", Sha256::digest(evidence)))
}

fn covered_by_suggestion(
    segment: &TranscriptSegment,
    detail: &RecordingDetail,
    suggestion: &SpeakerSuggestion,
) -> bool {
    if segment.recording_id != suggestion.recording_id
        || segment.track_id.as_ref() != Some(&suggestion.track_id)
    {
        return false;
    }
    let Some(track) = detail.tracks.iter().find(|track| {
        track.id == suggestion.track_id && track.recording_id == suggestion.recording_id
    }) else {
        return false;
    };
    crate::reliable_local_bounds(segment, track)
        .is_some_and(|(start, end)| start >= suggestion.start_ms && end <= suggestion.end_ms)
}
fn suggestion_can_assign(
    segment: &TranscriptSegment,
    detail: &RecordingDetail,
    suggestion: &SpeakerSuggestion,
) -> bool {
    covered_by_suggestion(segment, detail, suggestion)
        && jesinia_domain::corrections::resolve(&segment.id, &detail.corrections)
            .speaker
            .is_none()
}

operation_error!(ListSuggestionsError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(ResolveSuggestionError,sources{Persistence:PersistenceError=>"persistence",Invalid:ValidationError=>"invalid_input"},values{NotFound=>"not_found",Conflict=>"conflict"});
impl SpeakerService {
    /// Only current transcript segments fully covered by the compared source
    /// interval are offered. UI and resolution use the same evidence rule.
    pub async fn review_suggestion(
        &self,
        id: &str,
    ) -> Result<SpeakerSuggestionReview, ReviewSuggestionError> {
        let suggestion = self
            .queries
            .suggestion(id)
            .await?
            .ok_or_else(|| ReviewSuggestionError::NotFound(id.into()))?;
        let detail = self
            .library
            .detail(&suggestion.recording_id)
            .await?
            .ok_or_else(|| ReviewSuggestionError::NotFound(suggestion.recording_id.clone()))?;
        let eligible_segments = detail
            .segments
            .iter()
            .filter(|s| suggestion_can_assign(s, &detail, &suggestion))
            .cloned()
            .collect();
        Ok(SpeakerSuggestionReview {
            review_revision: suggestion_review_revision(&suggestion, &detail)?,
            outcome: suggestion_outcome(&suggestion, &detail),
            suggestion,
            eligible_segments,
        })
    }
    pub async fn suggestions(
        &self,
        recording: Option<&str>,
    ) -> Result<Vec<SpeakerSuggestion>, ListSuggestionsError> {
        Ok(self.queries.suggestions(recording).await?)
    }
    pub async fn resolve_suggestion(
        &self,
        input: ResolveSuggestionInput,
    ) -> Result<SuggestionResolution, ResolveSuggestionError> {
        if !["accept", "reject", "replace", "undo"].contains(&input.action.as_str()) {
            return Err(ValidationError("choose accept, reject, replace, or undo".into()).into());
        }
        self.suggestions.resolve_checked(input).await
    }
}

#[cfg(test)]
mod outcome_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_decision_reports_what_its_line_shows_now() {
        let suggestion: SpeakerSuggestion = serde_json::from_value(json!({
            "id":"s", "recording_id":"r", "track_id":"t", "start_ms":0, "end_ms":8000,
            "model":"m", "revision":"1",
            "policy":{"minimum_score":0.8,"minimum_margin":0.1,"minimum_examples":1},
            "decision":{"suggested_profile":"p","candidates":[],"reason":"meets_explicit_policy"},
            "created_at":"2026-01-01T00:00:00Z",
            "resolutions":[{"id":"d","suggestion_id":"s","action":"accept","profile_id":"p",
                "segment_id":"line","correction_id":"c","created_at":"2026-01-01T00:00:00Z"}]
        }))
        .unwrap();
        let mut detail: RecordingDetail = serde_json::from_value(json!({
            "recording":{"id":"r","source_key":"k","source_kind":"meeting","source_title":"t",
                "title_override":null,"created_at":"2026-01-01T00:00:00Z","duration_ms":null,
                "status":"completed","metadata":{},"original":{}},
            "tracks":[], "segments":[], "runs":[], "corrections":[], "attributions":[],
            "unmapped_corrected_segments":[]
        }))
        .unwrap();
        // The line it named is gone from the current transcript.
        assert_eq!(
            suggestion_outcome(&suggestion, &detail),
            SuggestionOutcome::LineGone {
                profile_id: "p".into()
            }
        );
        let mut undone = suggestion.clone();
        let mut last = undone.resolutions[0].clone();
        last.action = "undo".into();
        undone.resolutions.push(last);
        detail.corrections.clear();
        assert_eq!(
            suggestion_outcome(&undone, &detail),
            SuggestionOutcome::Open
        );
        let mut rejected = suggestion;
        rejected.resolutions[0] = SuggestionResolution {
            action: "reject".into(),
            profile_id: None,
            segment_id: None,
            correction_id: None,
            ..rejected.resolutions[0].clone()
        };
        assert_eq!(
            suggestion_outcome(&rejected, &detail),
            SuggestionOutcome::Rejected
        );
    }
}
