use super::*;
use crate::jobs::{
    OWNERSHIP_PROTOCOL, ProcessingOwnership, ProcessingQueries, RecoverProcessingJobsError,
    RecoveryOutcome, RecoveryWrites, recover_run,
};
use crate::processing_control::*;
use crate::transcripts::{
    CandidateDecision, CandidateRunOwner, CandidateSettlement, CandidateState,
    CreateTranscriptCandidate, TRANSCRIPT_CANDIDATE_KEY, TranscriptCandidate,
    TranscriptCandidateError, TranscriptCandidateWrites, TranscriptDecisionQueries,
};

/// YouTube shares the local meeting model without enabling meeting assistance.
pub fn uses_meeting_asr(recording: &Recording) -> bool {
    recording.source_kind == "youtube" || crate::meeting_assistance::is_meeting(recording)
}

#[derive(Debug, thiserror::Error)]
pub enum ProcessingError {
    #[error("processing cancelled; retained run {0}")]
    Cancelled(String),
    #[error("recording or track not found: {0}")]
    NotFound(String),
    #[error("source track unavailable or changed: {0}")]
    Unavailable(String),
    #[error("processing conflict: {0}")]
    Conflict(String),
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Engine(#[from] CapabilityError),
}
impl From<TranscriptCandidateError> for ProcessingError {
    fn from(error: TranscriptCandidateError) -> Self {
        match error {
            TranscriptCandidateError::Persistence(error) => Self::Persistence(error),
            TranscriptCandidateError::Invalid(message) => {
                Self::Invalid(ValidationError(message.into()))
            }
            other => Self::Conflict(other.to_string()),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunProcessingInput {
    pub recording_id: String,
    pub track_id: String,
    pub model: String,
    pub start_ms: i64,
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub word_timestamps: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineOutput {
    pub segments: Vec<TranscriptSegment>,
    pub intervals: Vec<SpeakerInterval>,
    pub raw: Value,
    pub metrics: Value,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreloadState {
    Preparing,
    Disabled,
    Unsupported,
    Busy,
    Reserved,
    Unverified,
    Failed,
    SelectionFailed,
    Loaded,
    Reused,
}
impl PreloadState {
    pub fn refresh_seconds(self) -> u64 {
        match self {
            Self::Loaded | Self::Reused | Self::Unsupported => 30,
            _ => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PreloadDiagnostic {
    pub state: PreloadState,
    pub elapsed_seconds: Option<f64>,
    pub next_check_seconds: Option<u64>,
}

#[async_trait]
pub trait SpeechProcessing: Send + Sync {
    /// Best-effort cache preparation. Never install weights or wait behind active work.
    async fn warm_dictation(&self, _model: &str) -> Result<PreloadState, CapabilityError> {
        Ok(PreloadState::Unsupported)
    }
    /// How long this process keeps the dictation model once it is loaded.
    fn set_dictation_residency(&self, _model: &str, _residency: DictationResidency) {}
    fn cancellation_mode(&self, _model: &str) -> &'static str {
        "at_engine_boundary"
    }
    async fn process_controlled(
        &self,
        request: &RunProcessingInput,
        track: &AudioTrack,
        run: &ProcessingRun,
        _control: ProcessingControl,
    ) -> Result<EngineOutput, CapabilityError> {
        self.process(request, track, run).await
    }
    async fn process(
        &self,
        request: &RunProcessingInput,
        track: &AudioTrack,
        run: &ProcessingRun,
    ) -> Result<EngineOutput, CapabilityError>;
}
#[derive(Debug, Clone)]
pub struct EmbeddingRequest {
    pub track: AudioTrack,
    pub start_ms: i64,
    pub end_ms: i64,
    pub model: String,
    /// Meeting analysis sets this so that dictation goes first.
    pub yields_to_dictation: bool,
}
#[async_trait]
pub trait VoiceEmbeddings: Send + Sync {
    async fn embed(&self, request: &EmbeddingRequest) -> Result<EmbeddingOutput, CapabilityError>;
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingOutput {
    pub model: String,
    pub revision: String,
    pub vector: Vec<f32>,
    pub metrics: Value,
}
#[async_trait]
pub trait RunWrites: RecoveryWrites {
    async fn start(&self, run: &ProcessingRun) -> Result<(), PersistenceError>;
    async fn finish(
        &self,
        run: &ProcessingRun,
        segments: &[TranscriptSegment],
    ) -> Result<(), PersistenceError>;
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicationGroup {
    pub id: String,
    pub track_ids: Vec<String>,
}
pub trait ProcessingReads: LibraryQueries + ProcessingQueries + TranscriptDecisionQueries {}
impl<T> ProcessingReads for T where T: LibraryQueries + ProcessingQueries + TranscriptDecisionQueries
{}

/// The plan ID is stored on every attempt. Together with the candidate marker
/// inserted by the start transaction it survives loss of a metadata checkpoint.
#[derive(Clone, Copy)]
pub(crate) enum CheckpointWorkflow<'a> {
    Meeting(&'a str),
    Analysis(&'a str),
}

impl CheckpointWorkflow<'_> {
    fn matches(self, run: &ProcessingRun) -> bool {
        match self {
            Self::Meeting(id) => run.configuration["meeting_finalization_id"] == id,
            Self::Analysis(id) => run.configuration["meeting_analysis_id"] == id,
        }
    }
}

pub(crate) struct CheckpointAsr<'a> {
    pub workflow: CheckpointWorkflow<'a>,
    pub revision: &'a str,
    pub tracks: &'a [String],
    pub source_sha256: Option<&'a str>,
    pub saved_run_id: Option<&'a str>,
}

enum CheckpointCandidate {
    New,
    Attached(TranscriptCandidate),
    Published(CheckpointPublication),
}

/// Durable workflow evidence, independent of subsequent Current membership.
pub(crate) struct CheckpointPublication {
    runs_by_track: std::collections::BTreeMap<String, String>,
    pub first_initialization: Option<String>,
}

impl CheckpointPublication {
    fn validate_tracks(&self, tracks: &[String]) -> Result<(), ProcessingError> {
        if tracks.len() != self.runs_by_track.len()
            || !self
                .runs_by_track
                .keys()
                .all(|track| tracks.contains(track))
        {
            return Err(ProcessingError::Conflict(
                "publication receipt does not cover the saved source inventory".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Default)]
struct RunContext<'a> {
    retry_of: Option<&'a ProcessingRun>,
    finalization: Option<(&'a str, &'a str)>,
    publication_group: Option<&'a PublicationGroup>,
    analysis: Option<(&'a str, &'a str)>,
    attribution_run: Option<&'a str>,
    source_sha256: Option<&'a str>,
}

enum RunPublication {
    Legacy,
    New(CreateTranscriptCandidate),
    Attached(CandidateRunOwner, Option<String>),
}

struct PreparedRun {
    request: RunProcessingInput,
    track: AudioTrack,
    run: ProcessingRun,
}

struct SettledRun {
    run: ProcessingRun,
    candidate: Option<CandidateSettlement>,
}

struct ActiveRun {
    owner: Option<CandidateRunOwner>,
    driver: tokio::task::JoinHandle<Result<SettledRun, ProcessingError>>,
}

impl ActiveRun {
    async fn settle(self) -> Result<SettledRun, ProcessingError> {
        self.driver.await.map_err(CapabilityError::new)?
    }
}

pub struct ProcessingService {
    queries: Arc<dyn ProcessingReads>,
    writes: Arc<dyn RunWrites>,
    models: Arc<dyn LocalModels>,
    engine: Arc<dyn SpeechProcessing>,
    candidates: Arc<dyn TranscriptCandidateWrites>,
    ownership: Arc<dyn ProcessingOwnership>,
    control_writes: Arc<dyn RunControlWrites>,
    readiness: tokio::sync::watch::Sender<Option<PreloadDiagnostic>>,
    residency_changed: tokio::sync::Notify,
}
impl ProcessingService {
    pub fn new(
        queries: Arc<dyn ProcessingReads>,
        writes: Arc<dyn RunWrites>,
        models: Arc<dyn LocalModels>,
        engine: Arc<dyn SpeechProcessing>,
        candidates: Arc<dyn TranscriptCandidateWrites>,
        ownership: Arc<dyn ProcessingOwnership>,
        control_writes: Arc<dyn RunControlWrites>,
    ) -> Self {
        Self {
            queries,
            writes,
            models,
            engine,
            candidates,
            ownership,
            control_writes,
            readiness: tokio::sync::watch::Sender::new(None),
            residency_changed: tokio::sync::Notify::new(),
        }
    }
    async fn selected_asr(&self, recording: &Recording) -> Result<String, CapabilityError> {
        let selected = self.models.selection().await?;
        Ok(if uses_meeting_asr(recording) {
            selected.meeting_asr_id().to_owned()
        } else {
            selected.asr
        })
    }
    pub async fn run(&self, request: RunProcessingInput) -> Result<ProcessingRun, ProcessingError> {
        self.run_inner(request, RunContext::default()).await
    }

    pub(crate) async fn run_meeting(
        &self,
        request: RunProcessingInput,
        checkpoint: &CheckpointAsr<'_>,
    ) -> Result<ProcessingRun, ProcessingError> {
        self.run_checkpoint_asr(request, checkpoint).await
    }

    pub(crate) async fn run_analysis(
        &self,
        request: RunProcessingInput,
        checkpoint: &CheckpointAsr<'_>,
    ) -> Result<ProcessingRun, ProcessingError> {
        self.run_checkpoint_asr(request, checkpoint).await
    }

    pub(crate) async fn run_analysis_diarization(
        &self,
        request: RunProcessingInput,
        id: &str,
        revision: &str,
        transcription: &str,
        prior: Option<&ProcessingRun>,
    ) -> Result<ProcessingRun, ProcessingError> {
        let retry = match prior {
            Some(prior) => Some(self.checkpoint_predecessor(prior).await?),
            None => None,
        };
        self.run_inner(
            request,
            RunContext {
                analysis: Some((id, revision)),
                attribution_run: Some(transcription),
                retry_of: retry.as_ref(),
                ..RunContext::default()
            },
        )
        .await
    }

    pub(crate) async fn has_candidate(&self, recording_id: &str) -> Result<bool, PersistenceError> {
        Ok(self
            .queries
            .transcript_candidate(recording_id)
            .await?
            .is_some())
    }

    async fn checkpoint_candidate(
        &self,
        detail: &RecordingDetail,
        workflow: CheckpointWorkflow<'_>,
        current: Option<TranscriptCandidate>,
    ) -> Result<CheckpointCandidate, ProcessingError> {
        let mut associated = None::<String>;
        for run in detail.runs.iter().filter(|run| workflow.matches(run)) {
            if let Some(owner) = candidate_owner(run)? {
                if associated
                    .as_ref()
                    .is_some_and(|id| *id != owner.candidate_id)
                {
                    return Err(ProcessingError::Conflict(
                        "workflow has multiple candidate identities".into(),
                    ));
                }
                associated = Some(owner.candidate_id);
            }
        }
        let Some(id) = associated else {
            return if current.is_some() {
                Err(ProcessingError::Conflict(
                    "recording already has a candidate owned by another request".into(),
                ))
            } else {
                Ok(CheckpointCandidate::New)
            };
        };
        let recording_id = &detail.recording.id;
        if let Some(receipt) = self.queries.candidate_decision(recording_id, &id).await? {
            if receipt.decision == CandidateDecision::Discard {
                return Err(ProcessingError::Conflict(
                    "the workflow candidate was explicitly discarded".into(),
                ));
            }
            let matching_workflow = match workflow {
                CheckpointWorkflow::Meeting(plan) => {
                    receipt.finalization_id.as_deref() == Some(plan)
                        && receipt.analysis_id.is_none()
                }
                CheckpointWorkflow::Analysis(plan) => {
                    receipt.analysis_id.as_deref() == Some(plan)
                        && receipt.finalization_id.is_none()
                }
            };
            if receipt.recording_id != *recording_id
                || receipt.candidate_id != id
                || !matching_workflow
            {
                return Err(ProcessingError::Conflict(
                    "acceptance receipt belongs to a different workflow".into(),
                ));
            }
            return Self::checkpoint_members(detail, workflow, &id, &receipt.run_ids, None);
        }

        // Initialization stamps the last settling run, and remains historical
        // evidence after replacement. Assistance applies its own Current guard.
        if let Some(run) = detail.runs.iter().find(|run| {
            workflow.matches(run)
                && run.configuration[TRANSCRIPT_CANDIDATE_KEY]["candidate_id"] == id
                && !run.configuration["transcript_initialization"].is_null()
        }) {
            let initialization = &run.configuration["transcript_initialization"];
            let run_ids: Vec<String> = serde_json::from_value(initialization["run_ids"].clone())
                .map_err(|_| {
                    ProcessingError::Conflict("invalid initialization source receipt".into())
                })?;
            if initialization["revision"].as_i64().is_none() || !run_ids.contains(&run.id) {
                return Err(ProcessingError::Conflict(
                    "invalid initialization receipt".into(),
                ));
            }
            return Self::checkpoint_members(detail, workflow, &id, &run_ids, Some(id.clone()));
        }

        let candidate = current.filter(|candidate| candidate.id == id).ok_or_else(|| {
            ProcessingError::Conflict("workflow candidate is absent without a durable decision or initialization receipt".into())
        })?;
        if candidate.state == CandidateState::Stale {
            return Err(ProcessingError::Conflict(
                "workflow candidate is stale".into(),
            ));
        }
        Ok(CheckpointCandidate::Attached(candidate))
    }

    fn checkpoint_members(
        detail: &RecordingDetail,
        workflow: CheckpointWorkflow<'_>,
        candidate_id: &str,
        run_ids: &[String],
        first_initialization: Option<String>,
    ) -> Result<CheckpointCandidate, ProcessingError> {
        let mut runs_by_track = std::collections::BTreeMap::new();
        for id in run_ids {
            let run = detail.runs.iter().find(|run| {
                &run.id == id
                    && run.recording_id == detail.recording.id
                    && run.status == "completed"
                    && run.kind == "transcription"
                    && workflow.matches(run)
            });
            let owner = match run {
                Some(run) => candidate_owner(run)?,
                None => None,
            };
            let Some(owner) = owner.filter(|owner| owner.candidate_id == candidate_id) else {
                return Err(ProcessingError::Conflict(
                    "publication receipt has a run outside the workflow candidate".into(),
                ));
            };
            if runs_by_track.insert(owner.track_id, id.clone()).is_some() {
                return Err(ProcessingError::Conflict(
                    "publication receipt repeats a source".into(),
                ));
            }
        }
        if runs_by_track.is_empty() {
            return Err(ProcessingError::Conflict(
                "publication receipt has no sources".into(),
            ));
        }
        Ok(CheckpointCandidate::Published(CheckpointPublication {
            runs_by_track,
            first_initialization,
        }))
    }

    /// Re-read committed attempt provenance even if the reservation was released
    /// between terminal SQLite commit and the workflow checkpoint.
    pub(crate) async fn checkpoint_publication<'a>(
        &self,
        recording_id: &str,
        workflow: CheckpointWorkflow<'_>,
        tracks: &[String],
        checkpoints: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Option<CheckpointPublication>, ProcessingError> {
        let candidate = self.queries.transcript_candidate(recording_id).await?;
        let detail = self
            .queries
            .detail(recording_id)
            .await?
            .ok_or_else(|| ProcessingError::NotFound(recording_id.into()))?;
        if !detail.runs.iter().any(|run| {
            workflow.matches(run) && !run.configuration[TRANSCRIPT_CANDIDATE_KEY].is_null()
        }) {
            return Ok(None);
        }
        match self
            .checkpoint_candidate(&detail, workflow, candidate)
            .await?
        {
            CheckpointCandidate::Published(publication) => {
                publication.validate_tracks(tracks)?;
                if checkpoints.into_iter().any(|(track, run)| {
                    publication.runs_by_track.get(track).map(String::as_str) != Some(run)
                }) {
                    return Err(ProcessingError::Conflict(
                        "saved source checkpoint differs from the publication receipt".into(),
                    ));
                }
                Ok(Some(publication))
            }
            _ => Ok(None),
        }
    }

    async fn run_checkpoint_asr(
        &self,
        mut request: RunProcessingInput,
        checkpoint: &CheckpointAsr<'_>,
    ) -> Result<ProcessingRun, ProcessingError> {
        let candidate = self
            .queries
            .transcript_candidate(&request.recording_id)
            .await?;
        let detail = self
            .queries
            .detail(&request.recording_id)
            .await?
            .ok_or_else(|| ProcessingError::NotFound(request.recording_id.clone()))?;
        let compatible = |run: &&ProcessingRun| {
            checkpoint.workflow.matches(run)
                && compatible_checkpoint_run(run, &request, checkpoint.revision)
                && checkpoint.source_sha256.is_none_or(|hash| {
                    run.configuration["checkpoint_source_sha256"] == hash
                        && (run.status != "completed"
                            || run.result["metrics"]["source_sha256"] == hash)
                })
        };
        let publication = self
            .checkpoint_candidate(&detail, checkpoint.workflow, candidate)
            .await?;
        let track = detail
            .tracks
            .iter()
            .find(|track| {
                track.id == request.track_id && track.kind != TrackKind::Playback && track.available
            })
            .ok_or_else(|| ProcessingError::Unavailable(request.track_id.clone()))?;
        let mut predecessor = None;
        let owner = match publication {
            CheckpointCandidate::Published(publication) => {
                publication.validate_tracks(checkpoint.tracks)?;
                let run_id = publication.runs_by_track.get(&request.track_id);
                if checkpoint
                    .saved_run_id
                    .is_some_and(|saved| run_id.map(String::as_str) != Some(saved))
                {
                    return Err(ProcessingError::Conflict(
                        "saved source checkpoint differs from the publication receipt".into(),
                    ));
                }
                return detail
                    .runs
                    .iter()
                    .filter(compatible)
                    .find(|run| Some(&run.id) == run_id)
                    .cloned()
                    .ok_or_else(|| {
                        ProcessingError::Conflict(
                            "published candidate lacks the planned source receipt".into(),
                        )
                    });
            }
            CheckpointCandidate::Attached(candidate) => {
                let source = candidate
                    .sources
                    .iter()
                    .find(|source| source.track_id == track.id);
                if let Some(run_id) = source.and_then(|source| source.run_id.as_deref()) {
                    let run = detail
                        .runs
                        .iter()
                        .filter(compatible)
                        .find(|run| run.id == run_id)
                        .ok_or_else(|| {
                            ProcessingError::Conflict(
                                "candidate source no longer matches its receipt".into(),
                            )
                        })?;
                    if run.status == "completed" {
                        return Ok(run.clone());
                    }
                    predecessor = Some(self.checkpoint_predecessor(run).await?);
                } else if source.is_none() {
                    // Upgrade can retain a completed peer from a legacy cohort.
                    return legacy_checkpoint_run(
                        &detail,
                        checkpoint.workflow,
                        &request,
                        checkpoint.revision,
                    )
                    .filter(|run| run.status == "completed")
                    .cloned()
                    .ok_or_else(|| {
                        ProcessingError::Conflict("source is outside the pinned candidate".into())
                    });
                }
                if source.is_some_and(|source| source.run_id.is_none())
                    && let Some(legacy) = legacy_checkpoint_run(
                        &detail,
                        checkpoint.workflow,
                        &request,
                        checkpoint.revision,
                    )
                {
                    predecessor = Some(self.checkpoint_predecessor(legacy).await?);
                }
                Some(CandidateRunOwner {
                    candidate_id: candidate.id,
                    track_id: track.id.clone(),
                })
            }
            CheckpointCandidate::New => {
                if let Some(run) = legacy_checkpoint_run(
                    &detail,
                    checkpoint.workflow,
                    &request,
                    checkpoint.revision,
                ) {
                    if run.status == "completed" {
                        return Ok(run.clone());
                    }
                    predecessor = Some(self.checkpoint_predecessor(run).await?);
                }
                None
            }
        };
        let (model, readiness_seconds) = self
            .resolve_model(&mut request.model, &detail.recording)
            .await?;
        if model.category != "asr" || model.revision != checkpoint.revision {
            return Err(ProcessingError::Conflict(
                "pinned ASR model or revision changed".into(),
            ));
        }
        let pending_tracks = if owner.is_none() {
            let mut tracks = Vec::new();
            for id in checkpoint.tracks {
                if !detail
                    .tracks
                    .iter()
                    .any(|track| track.id == *id && track.kind != TrackKind::Playback)
                {
                    return Err(ProcessingError::Unavailable(id.clone()));
                }
                let mut peer = request.clone();
                peer.track_id.clone_from(id);
                if let Some(legacy) =
                    legacy_checkpoint_run(&detail, checkpoint.workflow, &peer, checkpoint.revision)
                {
                    if legacy.status == "completed" {
                        continue;
                    }
                    if legacy.status == "running" {
                        // Do not freeze a new cohort while a legacy peer could still publish.
                        self.checkpoint_predecessor(legacy).await?;
                    }
                }
                tracks.push(id.clone());
            }
            tracks
        } else {
            Vec::new()
        };
        let mut context = RunContext {
            retry_of: predecessor.as_ref(),
            source_sha256: checkpoint.source_sha256,
            ..RunContext::default()
        };
        match checkpoint.workflow {
            CheckpointWorkflow::Meeting(id) => {
                context.finalization = Some((id, checkpoint.revision))
            }
            CheckpointWorkflow::Analysis(id) => context.analysis = Some((id, checkpoint.revision)),
        }
        let prepared = self.prepare_run(request, &detail, &model, readiness_seconds, context)?;
        let publication = match owner {
            Some(owner) => RunPublication::Attached(
                owner,
                predecessor
                    .as_ref()
                    .filter(|run| !run.configuration[TRANSCRIPT_CANDIDATE_KEY].is_null())
                    .map(|run| run.id.clone()),
            ),
            None => RunPublication::New(
                self.candidate_request(&prepared.run, pending_tracks)
                    .await?,
            ),
        };
        Ok(self
            .start_run(
                prepared,
                Self::source_control(&detail.recording, true),
                publication,
            )
            .await?
            .settle()
            .await?
            .run)
    }

    async fn checkpoint_predecessor(
        &self,
        run: &ProcessingRun,
    ) -> Result<ProcessingRun, ProcessingError> {
        if run.status == "running" {
            match recover_run(run, &*self.ownership, &*self.writes).await {
                Ok(RecoveryOutcome::Interrupted | RecoveryOutcome::AlreadySettled) => {}
                Ok(RecoveryOutcome::Active | RecoveryOutcome::Unmanaged) => {
                    return Err(ProcessingError::Conflict(
                        "source attempt still has a live or unmanaged owner".into(),
                    ));
                }
                Err(RecoverProcessingJobsError::Persistence(error)) => return Err(error.into()),
                Err(RecoverProcessingJobsError::Ownership(error)) => return Err(error.into()),
            }
        }
        self.queries
            .run(&run.id)
            .await?
            .filter(|run| matches!(run.status.as_str(), "failed" | "interrupted"))
            .ok_or_else(|| {
                ProcessingError::Conflict(
                    "source attempt changed; resume the saved workflow".into(),
                )
            })
    }

    async fn run_inner(
        &self,
        mut request: RunProcessingInput,
        context: RunContext<'_>,
    ) -> Result<ProcessingRun, ProcessingError> {
        let d = self
            .queries
            .detail(&request.recording_id)
            .await?
            .ok_or_else(|| ProcessingError::NotFound(request.recording_id.clone()))?;
        if d.tracks.iter().any(|track| {
            track.id == request.track_id && track.intentional_removal_plan_id().is_some()
        }) {
            return Err(ProcessingError::Unavailable(
                "audio was intentionally removed".into(),
            ));
        }
        let checkpointed = context.finalization.is_some() || context.analysis.is_some();
        let control = Self::source_control(&d.recording, checkpointed);
        let (model, readiness_seconds) =
            self.resolve_model(&mut request.model, &d.recording).await?;
        if context.attribution_run.is_some() && model.category != "diarization" {
            return Err(ProcessingError::Conflict(
                "analysis requires the pinned diarization model".into(),
            ));
        }
        let retry_owner = context.retry_of.map(candidate_owner).transpose()?.flatten();
        let retry_id = context.retry_of.map(|run| run.id.clone());
        let prepared = self.prepare_run(request, &d, &model, readiness_seconds, context)?;
        let publication = if let Some(owner) = retry_owner {
            RunPublication::Attached(owner, retry_id)
        } else if prepared.run.kind != "transcription" {
            RunPublication::Legacy
        } else {
            RunPublication::New(
                self.candidate_request(&prepared.run, vec![prepared.track.id.clone()])
                    .await?,
            )
        };
        Ok(self
            .start_run(prepared, control, publication)
            .await?
            .settle()
            .await?
            .run)
    }

    fn source_control(recording: &Recording, checkpointed: bool) -> ProcessingControl {
        let priority = if checkpointed {
            ModelPriority::Background
        } else {
            ModelPriority::Standalone
        };
        if checkpointed || uses_meeting_asr(recording) {
            ProcessingControl::for_meeting(priority)
        } else {
            ProcessingControl::with_priority(priority)
        }
    }

    async fn resolve_model(
        &self,
        id: &mut String,
        recording: &Recording,
    ) -> Result<(ModelInfo, f64), ProcessingError> {
        if id == "selected-asr" {
            *id = self.selected_asr(recording).await?;
        } else if id == "selected-diarization" {
            *id = self.models.selection().await?.diarization;
        }
        let checking = std::time::Instant::now();
        let model = self.models.readiness(id).await?;
        if !model.verified {
            return Err(CapabilityError::message(
                "model is not verified; explicitly install/verify it first",
            )
            .into());
        }
        id.clone_from(&model.id);
        Ok((model, checking.elapsed().as_secs_f64()))
    }

    fn prepare_run(
        &self,
        request: RunProcessingInput,
        d: &RecordingDetail,
        model: &ModelInfo,
        readiness_seconds: f64,
        context: RunContext<'_>,
    ) -> Result<PreparedRun, ProcessingError> {
        let RunContext {
            retry_of,
            finalization,
            publication_group,
            analysis,
            attribution_run,
            source_sha256,
        } = context;
        if request.start_ms < 0 || request.duration_ms.is_some_and(|d| d <= 0 || d > 7_200_000) {
            return Err(ValidationError("processing interval must be positive, <=2 hours, and start at a nonnegative position".into()).into());
        }
        let track = d
            .tracks
            .iter()
            .find(|t| t.id == request.track_id)
            .ok_or_else(|| ProcessingError::NotFound(request.track_id.clone()))?;
        if track
            .duration_ms
            .is_some_and(|duration| request.start_ms >= duration)
            || request
                .start_ms
                .checked_add(request.duration_ms.unwrap_or(0))
                .is_none()
        {
            return Err(ValidationError(
                "processing interval starts outside the source or overflows its timing range"
                    .into(),
            )
            .into());
        }
        if model.category == "asr" && finalization.is_none() && analysis.is_none() {
            if track.kind == TrackKind::Playback {
                return Err(ValidationError(
                    "transcription requires an authoritative source track".into(),
                )
                .into());
            }
            if request.duration_ms.is_none()
                && track
                    .duration_ms
                    .is_none_or(|duration| duration - request.start_ms > 7_200_000)
            {
                return Err(ValidationError(
                    "unknown duration or more than two hours; specify a bounded interval".into(),
                )
                .into());
            }
        }
        if !track.available {
            return Err(ProcessingError::Unavailable(track.path.clone()));
        }
        if request.word_timestamps && !model.experimental_word_timestamps {
            return Err(ValidationError(
                "selected model does not support experimental word timestamps".into(),
            )
            .into());
        }
        if retry_of.is_some_and(|old| old.model != model.id || old.model_revision != model.revision)
            || finalization.is_some_and(|(_, revision)| revision != model.revision)
            || analysis.is_some_and(|(_, revision)| revision != model.revision)
        {
            return Err(ProcessingError::Conflict("model revision changed; start an explicit new transcription instead of retrying old settings".into()));
        }
        let run = ProcessingRun {
            id: new_id(),
            recording_id: request.recording_id.clone(),
            kind: if model.category == "asr" {
                "transcription"
            } else {
                "diarization"
            }
            .into(),
            model: model.id.clone(),
            model_revision: model.revision.clone(),
            status: "running".into(),
            started_at: now(),
            completed_at: None,
            configuration: json!({"model_readiness_seconds":readiness_seconds,"request":request,"track":track,"receipt":receipt(),"ownership_protocol":OWNERSHIP_PROTOCOL,"control_protocol":CONTROL_PROTOCOL,"cancellation_mode":self.engine.cancellation_mode(&request.model),"retry_of_run_id":retry_of.map(|r| &r.id),"meeting_finalization_id":finalization.map(|(id,_)|id),"publication_group":publication_group,"meeting_analysis_id":analysis.map(|(id,_)|id),"attribution_transcription_run_id":attribution_run,"checkpoint_source_sha256":source_sha256}),
            result: Value::Null,
            error: None,
        };
        Ok(PreparedRun {
            request,
            track: track.clone(),
            run,
        })
    }

    async fn candidate_request(
        &self,
        run: &ProcessingRun,
        track_ids: Vec<String>,
    ) -> Result<CreateTranscriptCandidate, ProcessingError> {
        let selection = self
            .queries
            .transcript_selection(&run.recording_id)
            .await?
            .ok_or_else(|| ProcessingError::NotFound(run.recording_id.clone()))?;
        Ok(CreateTranscriptCandidate {
            recording_id: run.recording_id.clone(),
            expected_revision: selection.revision,
            track_ids,
            model: run.model.clone(),
            model_revision: run.model_revision.clone(),
        })
    }

    async fn start_run(
        &self,
        prepared: PreparedRun,
        control: ProcessingControl,
        publication: RunPublication,
    ) -> Result<ActiveRun, ProcessingError> {
        let PreparedRun {
            request,
            track,
            mut run,
        } = prepared;
        let _lease =
            self.ownership.try_acquire(&run.id).await?.ok_or_else(|| {
                ProcessingError::Conflict("new run ownership is already held".into())
            })?;
        let owner = match publication {
            RunPublication::Legacy => {
                self.writes.start(&run).await?;
                None
            }
            RunPublication::New(input) => {
                let (owner, started) = self
                    .candidates
                    .create_and_start_candidate_run(&input, &run)
                    .await?;
                run = started;
                Some(owner)
            }
            RunPublication::Attached(owner, predecessor) => {
                run = self
                    .candidates
                    .start_candidate_run(&owner, &run, predecessor.as_deref())
                    .await?;
                Some(owner)
            }
        };
        let engine = self.engine.clone();
        let writes = self.writes.clone();
        let candidates = self.candidates.clone();
        let queries = self.queries.clone();
        let control_writes = self.control_writes.clone();
        let attempt = owner.clone();
        // The driver owns the lease independently of its caller. Dropping a UI
        // waiter must not release ownership while a blocking SDK still runs.
        let driver = tokio::spawn(async move {
            let _lease = _lease;
            let mut persistence_failure = None;
            let mut saved_sequence = None;
            let output = {
                let worker = engine.process_controlled(&request, &track, &run, control.clone());
                tokio::pin!(worker);
                loop {
                    tokio::select! {
                        result = &mut worker => break result,
                        _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {
                            match queries.control_state(&run.id).await {
                                Ok(Some(state)) if state.status != "running" || state.cancellation_requested_at.is_some() => {
                                    control.request_cancellation();
                                    if state.status != "running" {
                                        // Discard settled this attempt. Drain the engine while retaining its lease.
                                        break worker.await;
                                    }
                                },
                                Ok(Some(_)) => {},
                                Ok(None) => {
                                    control.request_cancellation();
                                    persistence_failure = Some(PersistenceError::new(std::io::Error::other("active run disappeared")));
                                },
                                Err(e) => {
                                    control.request_cancellation();
                                    persistence_failure = Some(e);
                                },
                            }
                            let progress = control.snapshot();
                            if saved_sequence != Some(progress.sequence) && persistence_failure.is_none() {
                                match control_writes.save_progress(&run.id, &progress).await {
                                    Ok(true) => saved_sequence = Some(progress.sequence),
                                    Ok(false) => {
                                        control.request_cancellation();
                                        persistence_failure = Some(PersistenceError::new(std::io::Error::other("active progress was not saved")));
                                    },
                                    Err(e) => {
                                        control.request_cancellation();
                                        persistence_failure = Some(e);
                                    },
                                }
                            }
                        }
                    }
                }
            };
            // Observe a request that raced with the final worker callback.
            if queries
                .control_state(&run.id)
                .await?
                .is_some_and(|s| s.cancellation_requested_at.is_some())
            {
                control.request_cancellation();
            }
            let output = output.and_then(|output| {
                if let Some(source) = run.configuration["checkpoint_source_sha256"].as_str()
                    && output.metrics["source_sha256"] != source
                {
                    return Err(CapabilityError::message("source content changed since analysis was planned"));
                }
                let mut ids = std::collections::BTreeSet::new();
                for segment in &output.segments {
                    segment.validate().map_err(CapabilityError::new)?;
                    if segment.recording_id != run.recording_id || segment.run_id != run.id
                        || segment.track_id.as_deref() != Some(track.id.as_str()) || !ids.insert(&segment.id) {
                        return Err(CapabilityError::message("engine returned a segment outside its recording/run/track or a duplicate ID"));
                    }
                }
                for interval in &output.intervals {
                    interval.validate().map_err(CapabilityError::new)?;
                    if interval.track_id.as_deref() != Some(track.id.as_str()) {
                        return Err(CapabilityError::message("engine returned speaker activity for a different track"));
                    }
                }
                Ok(output)
            });
            run.completed_at = Some(now());
            let mut segments = vec![];
            let mut engine_error = None;
            match output {
                Ok(output) => {
                    segments = output.segments;
                    run.status = "completed".into();
                    run.result = json!({"raw":output.raw,"intervals":output.intervals,"metrics":output.metrics});
                }
                Err(error) => {
                    run.status = "failed".into();
                    run.error = Some(error.to_string());
                    run.result = json!({"worker_error":error.to_string()});
                    engine_error = Some(error);
                }
            }
            if control.is_cancelled() {
                run.status = "interrupted".into();
                run.error = Some(if persistence_failure.is_some() {
                    "Stopped after progress/control persistence failed; source audio and completed chunks retained"
                } else {
                    "Cancellation requested; worker stopped, source audio and completed chunk artifacts retained"
                }.into());
                if !segments.is_empty() {
                    run.result["unpublished_segments"] = json!(segments);
                }
                segments.clear();
            }
            let mut progress = control.snapshot();
            progress.sequence += 1;
            progress.stage = match run.status.as_str() {
                "completed" => ProcessingStage::Completed,
                "interrupted" => ProcessingStage::Interrupted,
                _ => ProcessingStage::Failed,
            };
            run.result["progress"] = json!(progress);
            let candidate = match settle_run(
                &*writes,
                &*candidates,
                attempt.as_ref(),
                &run,
                &segments,
            )
            .await
            {
                Ok(settlement) => settlement,
                Err(error) => {
                    if run.status == "interrupted"
                        || !queries.control_state(&run.id).await?.is_some_and(|s| {
                            s.status == "running" && s.cancellation_requested_at.is_some()
                        })
                    {
                        return Err(error);
                    }
                    // The settlement write arbitrates cancellation versus completion.
                    run.status = "interrupted".into();
                    run.error = Some("Cancellation won terminal settlement; worker stopped, output retained without publication".into());
                    run.result["unpublished_segments"] = json!(segments);
                    progress.stage = ProcessingStage::Interrupted;
                    run.result["progress"] = json!(progress);
                    settle_run(&*writes, &*candidates, attempt.as_ref(), &run, &[]).await?
                }
            };
            if let Some(error) = persistence_failure {
                return Err(ProcessingError::Persistence(error));
            }
            match run.status.as_str() {
                "completed" => Ok(SettledRun { run, candidate }),
                "interrupted" => Err(ProcessingError::Cancelled(run.id)),
                _ => Err(ProcessingError::Engine(engine_error.unwrap_or_else(|| {
                    CapabilityError::message(
                        run.error.unwrap_or_else(|| "processing failed".into()),
                    )
                }))),
            }
        });
        Ok(ActiveRun { owner, driver })
    }
}

fn candidate_owner(run: &ProcessingRun) -> Result<Option<CandidateRunOwner>, ProcessingError> {
    let marker = &run.configuration[TRANSCRIPT_CANDIDATE_KEY];
    if marker.is_null() {
        return Ok(None);
    }
    serde_json::from_value(marker.clone())
        .map(Some)
        .map_err(|error| ValidationError(format!("invalid candidate provenance: {error}")).into())
}

fn compatible_checkpoint_run(
    run: &ProcessingRun,
    request: &RunProcessingInput,
    revision: &str,
) -> bool {
    run.kind == "transcription"
        && run.recording_id == request.recording_id
        && run.model == request.model
        && run.model_revision == revision
        && run.configuration["track"]["id"] == request.track_id
        && run.configuration["request"].get("duration_ms").is_some()
        && serde_json::from_value::<RunProcessingInput>(run.configuration["request"].clone())
            .is_ok_and(|saved| saved == *request)
}

fn legacy_checkpoint_run<'a>(
    detail: &'a RecordingDetail,
    workflow: CheckpointWorkflow<'_>,
    request: &RunProcessingInput,
    revision: &str,
) -> Option<&'a ProcessingRun> {
    detail.runs.iter().rev().find(|run| {
        run.configuration[TRANSCRIPT_CANDIDATE_KEY].is_null()
            && workflow.matches(run)
            && compatible_checkpoint_run(run, request, revision)
    })
}

async fn settle_run(
    writes: &dyn RunWrites,
    candidates: &dyn TranscriptCandidateWrites,
    owner: Option<&CandidateRunOwner>,
    run: &ProcessingRun,
    segments: &[TranscriptSegment],
) -> Result<Option<CandidateSettlement>, ProcessingError> {
    if let Some(owner) = owner {
        Ok(Some(
            candidates
                .finish_candidate_run(owner, run, segments)
                .await?,
        ))
    } else {
        writes.finish(run, segments).await?;
        Ok(None)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RetryProcessingError {
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error("{0}")]
    Processing(#[from] ProcessingError),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Invalid(String),
}
impl RetryProcessingError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Persistence(_) => "persistence",
            Self::Processing(ProcessingError::Cancelled(_)) => "cancelled",
            Self::Processing(_) => "nested",
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            Self::Invalid(_) => "invalid_input",
        }
    }
}
impl ProcessingService {
    pub async fn retry(&self, run_id: &str) -> Result<ProcessingRun, RetryProcessingError> {
        let prior = self
            .queries
            .run(run_id)
            .await?
            .ok_or_else(|| RetryProcessingError::NotFound(run_id.into()))?;
        if !["failed", "interrupted"].contains(&prior.status.as_str()) {
            return Err(RetryProcessingError::Conflict("only failed or interrupted runs can be retried; recover an abandoned running job first".into()));
        }
        let mut request: RunProcessingInput = serde_json::from_value(prior.configuration["request"].clone())
            .map_err(|_| RetryProcessingError::Invalid("this run has no reproducible speech request; cluster edits must be repeated explicitly".into()))?;
        request.model = prior.model.clone();
        if request.recording_id != prior.recording_id {
            return Err(RetryProcessingError::Invalid(
                "stored request belongs to a different recording".into(),
            ));
        }
        let meeting_id = prior.configuration["meeting_finalization_id"].as_str();
        let analysis_id = prior.configuration["meeting_analysis_id"].as_str();
        if prior.kind == "transcription"
            && (meeting_id.is_some() || analysis_id.is_some())
            && candidate_owner(&prior)?.is_none()
        {
            return Err(RetryProcessingError::Conflict(
                "resume the saved meeting workflow to retry a pre-upgrade source".into(),
            ));
        }
        let _analysis_lease = if prior.kind == "diarization" {
            if let Some(id) = analysis_id {
                let key = stable_id("meeting-analysis-controller", &request.recording_id);
                let lease = self
                    .ownership
                    .try_acquire(&key)
                    .await
                    .map_err(ProcessingError::from)?
                    .ok_or_else(|| {
                        RetryProcessingError::Conflict(
                            "analysis already owns the source retry".into(),
                        )
                    })?;
                let detail = self
                    .queries
                    .detail(&request.recording_id)
                    .await?
                    .ok_or_else(|| RetryProcessingError::NotFound(request.recording_id.clone()))?;
                let latest = detail.runs.iter().rev().find(|run| {
                    run.kind == "diarization"
                        && run.configuration["meeting_analysis_id"] == id
                        && run.configuration["request"] == prior.configuration["request"]
                });
                if detail.recording.metadata["meeting_analysis"]["id"] != id
                    || latest.is_none_or(|run| run.id != prior.id)
                {
                    return Err(RetryProcessingError::Conflict(
                        "analysis source attempt was superseded".into(),
                    ));
                }
                Some(lease)
            } else {
                None
            }
        } else {
            None
        };
        let publication_group: Option<PublicationGroup> = if prior.kind == "transcription" {
            None
        } else {
            prior
                .configuration
                .get("publication_group")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| {
                    RetryProcessingError::Invalid(format!("invalid publication group: {e}"))
                })?
        };
        Ok(self
            .run_inner(
                request,
                RunContext {
                    retry_of: Some(&prior),
                    finalization: meeting_id.map(|id| (id, prior.model_revision.as_str())),
                    publication_group: publication_group.as_ref(),
                    analysis: analysis_id.map(|id| (id, prior.model_revision.as_str())),
                    attribution_run: prior.configuration["attribution_transcription_run_id"]
                        .as_str(),
                    source_sha256: prior.configuration["checkpoint_source_sha256"].as_str(),
                },
            )
            .await?)
    }
}
#[derive(Debug, thiserror::Error)]
pub enum TranscribeRecordingError {
    #[error(transparent)]
    Read(#[from] PersistenceError),
    #[error("{0}")]
    Processing(#[from] ProcessingError),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("recording {recording_id} transcription is incomplete; retained source results")]
    Incomplete {
        recording_id: String,
        completed_run_ids: Vec<String>,
        failures: Vec<SourceProcessingFailure>,
    },
}
impl TranscribeRecordingError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Read(_) => "persistence",
            Self::Processing(ProcessingError::Cancelled(_)) => "cancelled",
            Self::Processing(_) => "nested",
            Self::NotFound(_) => "not_found",
            Self::Unavailable(_) => "source",
            Self::Incomplete { .. } => "processing",
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceProcessingFailure {
    pub track_id: String,
    pub error: String,
}
impl TranscribeRecordingError {
    pub fn retained(&self) -> Option<Value> {
        match self {
            Self::Incomplete {
                recording_id,
                completed_run_ids,
                failures,
            } => Some(
                json!({"recording_id":recording_id,"completed_run_ids":completed_run_ids,"failures":failures}),
            ),
            _ => None,
        }
    }
}
#[derive(Debug, Clone)]
pub struct TranscribeRecordingInput {
    pub id: String,
    pub model: String,
}
impl ProcessingService {
    /// Full source-aware final pass. Playback is never silently substituted for missing raw sources.
    pub async fn recording(
        &self,
        input: TranscribeRecordingInput,
    ) -> Result<Vec<ProcessingRun>, TranscribeRecordingError> {
        Ok(self.recording_inner(input, None).await?.runs)
    }
    /// Keeps the chosen residency in effect until dropped. A process runs one of
    /// these: the desktop library session, or a CLI listener for its lifetime.
    pub async fn keep_dictation_ready(&self, mut report: impl FnMut(PreloadDiagnostic) + Send) {
        let mut publish = |diagnostic| {
            self.readiness.send_replace(Some(diagnostic));
            report(diagnostic);
        };
        loop {
            let start = std::time::Instant::now();
            publish(PreloadDiagnostic {
                state: PreloadState::Preparing,
                elapsed_seconds: None,
                next_check_seconds: None,
            });
            let state = match self.models.selection().await {
                Ok(selected) => {
                    self.engine
                        .set_dictation_residency(&selected.asr, selected.dictation_residency);
                    if selected.dictation_residency == DictationResidency::Always {
                        self.engine
                            .warm_dictation(&selected.asr)
                            .await
                            .unwrap_or(PreloadState::Failed)
                    } else {
                        PreloadState::Disabled
                    }
                }
                Err(_) => PreloadState::SelectionFailed,
            };
            let seconds = state.refresh_seconds();
            publish(PreloadDiagnostic {
                state,
                elapsed_seconds: Some(start.elapsed().as_secs_f64()),
                next_check_seconds: Some(seconds),
            });
            // Changes from other processes are seen at the next refresh.
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(seconds)) => {}
                _ = self.residency_changed.notified() => {}
            }
        }
    }
    /// Applies a preference saved by this process without waiting for a refresh.
    pub fn refresh_dictation_residency(&self) {
        self.residency_changed.notify_one();
    }
    /// Observes the loop owned elsewhere in this process, without starting one.
    pub(crate) async fn follow_dictation_readiness(
        &self,
        mut report: impl FnMut(PreloadDiagnostic) + Send,
    ) {
        let mut updates = self.readiness.subscribe();
        loop {
            let latest = *updates.borrow_and_update();
            if let Some(diagnostic) = latest {
                report(diagnostic);
            }
            if updates.changed().await.is_err() {
                return std::future::pending().await;
            }
        }
    }

    /// The dictation pass waits for the engine instead of failing busy.
    pub(crate) async fn dictation_recording(
        &self,
        input: TranscribeRecordingInput,
        control: ProcessingControl,
    ) -> Result<RecordingTranscription, TranscribeRecordingError> {
        self.recording_inner(input, Some(control)).await
    }

    async fn recording_inner(
        &self,
        input: TranscribeRecordingInput,
        foreground: Option<ProcessingControl>,
    ) -> Result<RecordingTranscription, TranscribeRecordingError> {
        let TranscribeRecordingInput {
            id,
            model: mut model_id,
        } = input;
        let d = self
            .queries
            .detail(&id)
            .await?
            .ok_or_else(|| TranscribeRecordingError::NotFound(id.clone()))?;
        let inventory: Vec<_> = d
            .tracks
            .iter()
            .filter(|t| t.kind != TrackKind::Playback)
            .collect();
        if !inventory.iter().any(|track| track.available) {
            return Err(TranscribeRecordingError::Unavailable(
                "no authoritative source audio".into(),
            ));
        }
        // One actual model and revision for every source, even if settings change.
        let (model, readiness_seconds) = self.resolve_model(&mut model_id, &d.recording).await?;
        let legacy_group = (model.category != "asr").then(|| PublicationGroup {
            id: new_id(),
            track_ids: inventory.iter().map(|track| track.id.clone()).collect(),
        });
        let mut result = RecordingTranscription {
            runs: vec![],
            initialized: false,
        };
        let mut failures = vec![];
        let mut candidate_id: Option<String> = None;
        for track in &inventory {
            if !track.available {
                failures.push(SourceProcessingFailure {
                    track_id: track.id.clone(),
                    error: "authoritative source unavailable".into(),
                });
                continue;
            }
            let prepared = match self.prepare_run(
                RunProcessingInput {
                    recording_id: id.clone(),
                    track_id: track.id.clone(),
                    model: model_id.clone(),
                    start_ms: 0,
                    duration_ms: None,
                    word_timestamps: false,
                },
                &d,
                &model,
                readiness_seconds,
                RunContext {
                    publication_group: legacy_group.as_ref(),
                    ..RunContext::default()
                },
            ) {
                Ok(prepared) => prepared,
                Err(error) => {
                    failures.push(SourceProcessingFailure {
                        track_id: track.id.clone(),
                        error: error.to_string(),
                    });
                    continue;
                }
            };
            let publication = if legacy_group.is_some() {
                RunPublication::Legacy
            } else if let Some(id) = &candidate_id {
                RunPublication::Attached(
                    CandidateRunOwner {
                        candidate_id: id.clone(),
                        track_id: track.id.clone(),
                    },
                    None,
                )
            } else {
                RunPublication::New(
                    self.candidate_request(
                        &prepared.run,
                        inventory.iter().map(|track| track.id.clone()).collect(),
                    )
                    .await?,
                )
            };
            let control = foreground
                .clone()
                .unwrap_or_else(|| Self::source_control(&d.recording, false));
            let active = self.start_run(prepared, control, publication).await?;
            if candidate_id.is_none() {
                candidate_id = active
                    .owner
                    .as_ref()
                    .map(|owner| owner.candidate_id.clone());
            }
            match active.settle().await {
                Ok(settled) => {
                    result.initialized |= matches!(
                        settled.candidate,
                        Some(CandidateSettlement::Initialized { .. })
                    );
                    result.runs.push(settled.run);
                }
                Err(error @ ProcessingError::Engine(_)) => failures.push(SourceProcessingFailure {
                    track_id: track.id.clone(),
                    error: error.to_string(),
                }),
                Err(error) => return Err(error.into()),
            }
        }
        if !failures.is_empty() {
            return Err(TranscribeRecordingError::Incomplete {
                recording_id: id,
                completed_run_ids: result.runs.iter().map(|run| run.id.clone()).collect(),
                failures,
            });
        }
        Ok(result)
    }
}

pub(crate) struct RecordingTranscription {
    pub runs: Vec<ProcessingRun>,
    pub initialized: bool,
}
