//! Durable post-capture work. Raw audio is imported before any inference begins.
use super::*;
use crate::{
    capture::{CaptureRecordingInput, CaptureService, CaptureStopReason},
    jobs::{ProcessingLease, ProcessingOwnership},
    processing::{CheckpointAsr, CheckpointWorkflow, ProcessingService, RunProcessingInput},
};
use std::sync::atomic::AtomicBool;

pub mod worker;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompletedMeetingTrack {
    pub track_id: String,
    pub run_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MeetingTrackFailure {
    pub track_id: Option<String>,
    pub message: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MeetingFinalization {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker_analysis: Option<crate::analysis::AnalysisRecipe>,
    pub id: String,
    pub recording_id: String,
    pub model: String,
    pub model_revision: String,
    pub status: String,
    pub track_ids: Vec<String>,
    pub completed: Vec<CompletedMeetingTrack>,
    pub failures: Vec<MeetingTrackFailure>,
    /// Queue visibility is independent of completion and never discards checkpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_at: Option<String>,
    /// Only the split capture-and-save workflow opts into background dispatch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background_dispatch: bool,
    pub attempts: u32,
    pub updated_at: String,
}
impl MeetingFinalization {
    pub fn needs_attention(&self, recording: &Recording) -> bool {
        self.status != "completed"
            || (self.speaker_analysis.is_some()
                && recording.metadata["meeting_analysis"]["status"] != "completed")
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.version != 1
            || Uuid::parse_str(&self.id).is_err()
            || self.model.trim().is_empty()
            || self.model_revision.trim().is_empty()
            || !["pending", "running", "completed", "failed"].contains(&self.status.as_str())
        {
            return Err(ValidationError("invalid meeting finalization plan".into()));
        }
        if let Some(recipe) = &self.speaker_analysis {
            recipe.validate()?;
        }
        let unique: std::collections::BTreeSet<_> = self.track_ids.iter().collect();
        if unique.len() != self.track_ids.len()
            || self.track_ids.iter().any(|id| id.trim().is_empty())
        {
            return Err(ValidationError(
                "invalid finalization source identities".into(),
            ));
        }
        Ok(())
    }
    fn validate_for_recording(&self, recording_id: &str) -> Result<(), ValidationError> {
        self.validate()?;
        if self.recording_id != recording_id {
            return Err(ValidationError(
                "saved finalization belongs to another recording".into(),
            ));
        }
        Ok(())
    }
    pub(crate) fn attach(&self, bundle: &mut ImportBundle) -> Result<(), ValidationError> {
        self.validate()?;
        if !bundle.recording.metadata.is_object() {
            return Err(ValidationError("capture metadata must be an object".into()));
        }
        let mut plan = self.clone();
        plan.recording_id = bundle.recording.id.clone();
        plan.track_ids = bundle
            .tracks
            .iter()
            .filter(|t| t.kind != TrackKind::Playback)
            .map(|t| t.id.clone())
            .collect();
        bundle.recording.metadata["meeting_finalization"] =
            serde_json::to_value(plan).map_err(|e| ValidationError(e.to_string()))?;
        Ok(())
    }
}
#[async_trait]
pub trait MeetingFinalizationWrites: Send + Sync {
    /// Conditional replacement of only the workflow metadata. Titles, source
    /// provenance and other recording fields must not be replaced.
    async fn replace_finalization(
        &self,
        recording_id: &str,
        expected: Option<&MeetingFinalization>,
        next: &MeetingFinalization,
    ) -> Result<bool, PersistenceError>;
}
#[derive(Debug, thiserror::Error)]
pub enum FinalizeMeetingError {
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Capability(#[from] CapabilityError),
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error("recording not found: {0}")]
    NotFound(String),
    #[error("meeting finalization conflict: {0}")]
    Conflict(String),
    #[error("recording {recording_id} is saved; speaker analysis needs attention")]
    Analysis {
        recording_id: String,
        #[source]
        source: Box<crate::analysis::AnalyzeMeetingError>,
    },
    #[error("recording {recording_id} is saved; final transcription needs attention")]
    Incomplete {
        recording_id: String,
        report: Box<MeetingFinalization>,
    },
}
impl FinalizeMeetingError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
            Self::Incomplete { .. } | Self::Analysis { .. } => "incomplete",
            Self::Invalid(_) => "invalid_input",
            Self::Persistence(_) => "persistence",
            Self::Capability(_) => "capability",
        }
    }
    pub fn retained(&self) -> Option<Value> {
        match self {
            Self::Analysis {
                recording_id,
                source,
            } => Some(
                json!({"recording_id":recording_id,"speaker_analysis":source.retained(),"failure":source.to_string()}),
            ),
            Self::Incomplete {
                recording_id,
                report,
            } => Some(json!({"recording_id":recording_id,"finalization":report})),
            _ => None,
        }
    }
}
#[derive(Debug, Clone)]
pub struct RestartRecognitionInput {
    pub recording_id: String,
    /// The unfinished analysis the user reviewed.
    pub expected_analysis_id: String,
}
/// An unfinished comparison that can't continue because the verified
/// references it started with have changed.
#[derive(Debug, Clone, PartialEq)]
pub struct RecognitionRestartOffer {
    pub recording_id: String,
    pub analysis_id: String,
}
#[derive(Debug, thiserror::Error)]
pub enum RestartRecognitionError {
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Capability(#[from] CapabilityError),
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Analysis(#[from] crate::analysis::AnalyzeMeetingError),
    #[error("recording not found: {0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
}
impl RestartRecognitionError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Persistence(_) => "persistence",
            Self::Capability(_) => "capability",
            Self::Invalid(_) => "invalid_input",
            Self::Analysis(source) => source.kind(),
            Self::NotFound(_) => "not_found",
            Self::Conflict(_) => "conflict",
        }
    }
}
#[derive(Debug, thiserror::Error)]
pub enum SaveMeetingError {
    #[error(transparent)]
    Capture(#[from] crate::capture::CaptureRecordingError),
    #[error(transparent)]
    Preparation(#[from] FinalizeMeetingError),
    #[error("speaker analysis preflight failed before capture: {0}")]
    AnalysisPreparation(#[source] Box<crate::analysis::AnalyzeMeetingError>),
}
impl SaveMeetingError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Capture(e) => e.kind(),
            Self::AnalysisPreparation(e) => e.kind(),
            Self::Preparation(e) => e.kind(),
        }
    }
}
#[derive(Debug, thiserror::Error)]
pub enum RecordMeetingError {
    #[error(transparent)]
    Save(#[from] SaveMeetingError),
    #[error("recording {recording_id} is saved, but meeting processing did not complete: {source}")]
    Finalization {
        recording_id: String,
        #[source]
        source: FinalizeMeetingError,
    },
}
impl RecordMeetingError {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Save(e) => e.kind(),
            Self::Finalization { source, .. } => source.kind(),
        }
    }
    pub fn retained_recording_id(&self) -> Option<&str> {
        match self {
            Self::Finalization { recording_id, .. } => Some(recording_id),
            _ => None,
        }
    }
}
#[derive(Debug)]
pub struct SavedMeeting {
    pub recording_id: String,
    /// The import included a pending finalization plan.
    pub pending_work: bool,
    /// Absent for older helpers and capture ports without a native stop report.
    pub stop_reason: Option<CaptureStopReason>,
    pub warnings: Vec<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct RecordedMeeting {
    pub recording_id: String,
    pub finalization: Option<MeetingFinalization>,
}
operation_error!(ListPendingMeetingsError,sources{Persistence:PersistenceError=>"persistence",Invalid:ValidationError=>"invalid_input"},values{});
#[derive(Debug, Clone)]
pub struct RecordMeetingInput {
    pub capture: CaptureRecordingInput,
    pub transcribe_after_stop: bool,
    pub analyze_speakers: bool,
    /// Opt-in identity comparison pinned into this new plan; `None` is off.
    /// Requires `analyze_speakers`.
    pub recognition: Option<crate::analysis::RecognitionConfig>,
}
#[derive(Debug, Clone)]
pub struct FinalizeMeetingInput {
    pub id: String,
    pub model: Option<String>,
}
#[derive(Debug, Clone)]
pub enum AutomaticMeetingEvent {
    Started(String),
    Finished(String),
}

struct MeetingAssistanceDispatch {
    service: Arc<crate::meeting_assistance::MeetingAssistanceService>,
    events: Option<tokio::sync::mpsc::UnboundedSender<AutomaticMeetingEvent>>,
}

pub struct MeetingService {
    capture: Arc<CaptureService>,
    queries: Arc<dyn LibraryQueries>,
    writes: Arc<dyn MeetingFinalizationWrites>,
    models: Arc<dyn LocalModels>,
    processing: Arc<ProcessingService>,
    ownership: Arc<dyn ProcessingOwnership>,
    analysis: Option<Arc<crate::analysis::MeetingAnalysisService>>,
    assistance: Option<MeetingAssistanceDispatch>,
}
impl MeetingService {
    pub fn new(
        capture: Arc<CaptureService>,
        queries: Arc<dyn LibraryQueries>,
        writes: Arc<dyn MeetingFinalizationWrites>,
        models: Arc<dyn LocalModels>,
        processing: Arc<ProcessingService>,
        ownership: Arc<dyn ProcessingOwnership>,
    ) -> Self {
        Self {
            capture,
            queries,
            writes,
            models,
            processing,
            ownership,
            analysis: None,
            assistance: None,
        }
    }
    pub fn with_analysis(mut self, analysis: Arc<crate::analysis::MeetingAnalysisService>) -> Self {
        self.analysis = Some(analysis);
        self
    }

    pub fn with_assistance(
        mut self,
        assistance: Arc<crate::meeting_assistance::MeetingAssistanceService>,
    ) -> Self {
        self.assistance = Some(MeetingAssistanceDispatch {
            service: assistance,
            events: None,
        });
        self
    }

    pub fn with_background_assistance(
        mut self,
        assistance: Arc<crate::meeting_assistance::MeetingAssistanceService>,
        events: tokio::sync::mpsc::UnboundedSender<AutomaticMeetingEvent>,
    ) -> Self {
        self.assistance = Some(MeetingAssistanceDispatch {
            service: assistance,
            events: Some(events),
        });
        self
    }

    async fn plan(&self, model: &str) -> Result<MeetingFinalization, FinalizeMeetingError> {
        let id = if model == "selected-asr" {
            self.models.selection().await?.meeting_asr_id().to_owned()
        } else {
            model.to_owned()
        };
        let model = self.models.readiness(&id).await?;
        if model.category != "asr" || !model.verified {
            return Err(ValidationError(format!("meeting transcription requires an installed, verified ASR model, and {id} is not one; record without it, install/verify it, or choose another meeting model")).into());
        }
        Ok(MeetingFinalization {
            speaker_analysis: None,
            version: 1,
            id: new_id(),
            recording_id: String::new(),
            model: model.id,
            model_revision: model.revision,
            status: "pending".into(),
            track_ids: vec![],
            completed: vec![],
            failures: vec![],
            dismissed_at: None,
            background_dispatch: false,
            attempts: 0,
            updated_at: now(),
        })
    }
    /// Capture and import audio with its frozen plan before any inference or assistance.
    pub async fn capture_and_save(
        &self,
        input: RecordMeetingInput,
        stop: Arc<AtomicBool>,
    ) -> Result<SavedMeeting, SaveMeetingError> {
        self.save_capture(input, stop, true).await
    }

    async fn save_capture(
        &self,
        input: RecordMeetingInput,
        stop: Arc<AtomicBool>,
        background_dispatch: bool,
    ) -> Result<SavedMeeting, SaveMeetingError> {
        let RecordMeetingInput {
            capture: mut request,
            transcribe_after_stop,
            analyze_speakers,
            recognition,
        } = input;
        if recognition.is_some() && !analyze_speakers {
            return Err(FinalizeMeetingError::Invalid(ValidationError(
                "recognition requires speaker analysis".into(),
            ))
            .into());
        }
        request
            .validate()
            .map_err(crate::capture::CaptureRecordingError::Invalid)?;
        request.final_transcription = if transcribe_after_stop || analyze_speakers {
            let mut plan = self.plan("selected-asr").await?;
            plan.background_dispatch = background_dispatch;
            if analyze_speakers {
                let service = self.analysis.as_ref().ok_or_else(|| {
                    FinalizeMeetingError::Conflict(
                        "speaker analysis is not configured at this entry point".into(),
                    )
                })?;
                let recipe = service
                    .prepare_recipe(recognition)
                    .await
                    .map_err(|source| SaveMeetingError::AnalysisPreparation(Box::new(source)))?;
                if recipe.asr.id != plan.model || recipe.asr.revision != plan.model_revision {
                    return Err(FinalizeMeetingError::Conflict(
                        "ASR selection changed during preflight; retry".into(),
                    )
                    .into());
                }
                plan.speaker_analysis = Some(recipe);
            }
            Some(plan)
        } else {
            None
        };
        let pending_work = request.final_transcription.is_some();
        let bundle = self.capture.record(request, stop).await?;
        let stop_reason =
            serde_json::from_value(bundle.recording.metadata["capture"]["stop_reason"].clone())
                .ok();
        Ok(SavedMeeting {
            recording_id: bundle.recording.id,
            pending_work,
            stop_reason,
            warnings: bundle.warnings,
        })
    }

    pub async fn record(
        &self,
        input: RecordMeetingInput,
        stop: Arc<AtomicBool>,
    ) -> Result<RecordedMeeting, RecordMeetingError> {
        let SavedMeeting {
            recording_id,
            pending_work,
            ..
        } = self.save_capture(input, stop, false).await?;
        let finalization = if pending_work {
            Some(
                self.finalize(crate::meeting::FinalizeMeetingInput {
                    id: recording_id.to_string(),
                    model: None,
                })
                .await
                .map_err(|source| RecordMeetingError::Finalization {
                    recording_id: recording_id.clone(),
                    source,
                })?,
            )
        } else {
            None
        };
        Ok(RecordedMeeting {
            recording_id,
            finalization,
        })
    }
    pub async fn pending(&self) -> Result<Vec<MeetingFinalization>, ListPendingMeetingsError> {
        Ok(self
            .pending_recordings()
            .await?
            .into_iter()
            .map(|(_, plan)| plan)
            .collect())
    }

    pub async fn pending_recordings(
        &self,
    ) -> Result<Vec<(Recording, MeetingFinalization)>, ListPendingMeetingsError> {
        let mut result = vec![];
        for recording in self.queries.list(None).await? {
            if let Some(plan) = Self::pending_plan(&recording)? {
                result.push((recording, plan));
            }
        }
        Ok(result)
    }

    /// Use the same attention rules for a single changed recording and a full queue read.
    pub fn pending_plan(
        recording: &Recording,
    ) -> Result<Option<MeetingFinalization>, ValidationError> {
        Ok(Self::read_plan(recording)?
            .filter(|plan| plan.dismissed_at.is_none() && plan.needs_attention(recording)))
    }

    /// Hide or restore a queue item without marking incomplete work successful.
    pub async fn set_dismissed(
        &self,
        id: &str,
        dismissed: bool,
    ) -> Result<MeetingFinalization, FinalizeMeetingError> {
        let detail = self
            .queries
            .detail(id)
            .await?
            .ok_or_else(|| FinalizeMeetingError::NotFound(id.into()))?;
        let plan = Self::read_plan(&detail.recording)?.ok_or_else(|| {
            FinalizeMeetingError::Conflict("This recording has no pending transcript.".into())
        })?;
        let _lease = self.ownership.try_acquire(&plan.id).await?.ok_or_else(|| {
            FinalizeMeetingError::Conflict(
                "This meeting is being processed. Wait for it to finish.".into(),
            )
        })?;
        if !plan.needs_attention(&detail.recording) {
            return Err(FinalizeMeetingError::Conflict(
                "This meeting has already finished.".into(),
            ));
        }
        if plan.dismissed_at.is_some() == dismissed {
            return Ok(plan);
        }
        let mut next = plan.clone();
        next.updated_at = now();
        next.dismissed_at = dismissed.then(|| next.updated_at.clone());
        // Restoring visibility still requires the user's explicit Resume.
        next.background_dispatch = false;
        self.save(&plan, &next).await?;
        Ok(next)
    }

    fn read_plan(recording: &Recording) -> Result<Option<MeetingFinalization>, ValidationError> {
        let Some(value) = recording
            .metadata
            .get("meeting_finalization")
            .filter(|v| !v.is_null())
        else {
            return Ok(None);
        };
        let plan: MeetingFinalization = serde_json::from_value(value.clone())
            .map_err(|e| ValidationError(format!("invalid saved finalization: {e}")))?;
        plan.validate_for_recording(&recording.id)?;
        Ok(Some(plan))
    }
    async fn save(
        &self,
        prior: &MeetingFinalization,
        next: &MeetingFinalization,
    ) -> Result<(), FinalizeMeetingError> {
        if !self
            .writes
            .replace_finalization(&next.recording_id, Some(prior), next)
            .await?
        {
            return Err(FinalizeMeetingError::Conflict(
                "saved plan changed; reload before continuing".into(),
            ));
        }
        Ok(())
    }
    /// Idempotent resume: the pinned model never follows a later selection change.
    /// Completed correlated source runs are reused after a checkpoint interruption.
    pub async fn finalize(
        &self,
        input: FinalizeMeetingInput,
    ) -> Result<MeetingFinalization, FinalizeMeetingError> {
        let id = input.id.as_str();
        let model = input.model.as_deref();
        let detail = self
            .queries
            .detail(id)
            .await?
            .ok_or_else(|| FinalizeMeetingError::NotFound(id.into()))?;
        if !detail.recording.metadata.is_object() {
            return Err(ValidationError("recording metadata is not an object".into()).into());
        }
        let plan = if let Some(plan) = Self::read_plan(&detail.recording)? {
            plan
        } else {
            let mut plan = self.plan(model.unwrap_or("selected-asr")).await?;
            plan.recording_id = id.into();
            plan.track_ids = detail
                .tracks
                .iter()
                .filter(|t| t.kind != TrackKind::Playback)
                .map(|t| t.id.clone())
                .collect();
            if !self.writes.replace_finalization(id, None, &plan).await? {
                return Err(FinalizeMeetingError::Conflict(
                    "another operation prepared final transcription; resume the saved plan".into(),
                ));
            }
            plan
        };
        if let Some(model) = model
            && model != "selected-asr"
            && model != plan.model
        {
            return Err(FinalizeMeetingError::Conflict("this recording already has a pinned finalization; use explicit transcribe-all for a new model".into()));
        }
        let prior_plan_id = plan.id.clone();
        let lease = self.ownership.try_acquire(&plan.id).await?.ok_or_else(|| {
            FinalizeMeetingError::Conflict("another process is finalizing this recording".into())
        })?;
        let detail = self
            .queries
            .detail(id)
            .await?
            .ok_or_else(|| FinalizeMeetingError::NotFound(id.into()))?;
        let plan = Self::read_plan(&detail.recording)?
            .ok_or_else(|| FinalizeMeetingError::Conflict("saved plan disappeared".into()))?;
        if plan.id != prior_plan_id {
            return Err(FinalizeMeetingError::Conflict(
                "saved plan was replaced while acquiring ownership".into(),
            ));
        }
        self.finalize_owned(detail, plan, lease).await
    }

    async fn finalize_owned(
        &self,
        detail: RecordingDetail,
        mut plan: MeetingFinalization,
        lease: Box<dyn ProcessingLease>,
    ) -> Result<MeetingFinalization, FinalizeMeetingError> {
        let id = detail.recording.id.as_str();
        if plan.status == "completed" {
            if !plan.track_ids.is_empty()
                && plan.track_ids.iter().all(|t| {
                    plan.completed.iter().any(|c| {
                        &c.track_id == t
                            && detail.runs.iter().any(|r| {
                                r.id == c.run_id
                                    && r.status == "completed"
                                    && r.kind == "transcription"
                                    && r.model == plan.model
                                    && r.model_revision == plan.model_revision
                                    && r.configuration["meeting_finalization_id"] == plan.id
                                    && r.configuration["track"]["id"] == *t
                                    && r.configuration["request"]["track_id"] == *t
                                    && r.configuration["request"]["start_ms"] == 0
                                    && r.configuration["request"]
                                        .get("duration_ms")
                                        .is_some_and(Value::is_null)
                                    && !r.configuration["request"]["word_timestamps"]
                                        .as_bool()
                                        .unwrap_or_default()
                            })
                    })
                })
            {
                self.processing
                    .checkpoint_publication(
                        id,
                        CheckpointWorkflow::Meeting(&plan.id),
                        &plan.track_ids,
                        plan.completed
                            .iter()
                            .map(|source| (source.track_id.as_str(), source.run_id.as_str())),
                    )
                    .await
                    .map_err(|error| FinalizeMeetingError::Conflict(error.to_string()))?;
                if plan.dismissed_at.is_some() {
                    let prior = plan.clone();
                    plan.dismissed_at = None;
                    plan.updated_at = now();
                    self.save(&prior, &plan).await?;
                }
                return self.finish_analysis(plan).await;
            }
            return Err(FinalizeMeetingError::Conflict(
                "completed plan has no matching durable source-run evidence".into(),
            ));
        }
        let prior = plan.clone();
        plan.dismissed_at = None;
        plan.status = "running".into();
        plan.attempts = plan
            .attempts
            .checked_add(1)
            .ok_or_else(|| ValidationError("finalization attempt counter overflow".into()))?;
        plan.failures.clear();
        plan.updated_at = now();
        self.save(&prior, &plan).await?;
        let mut checkpoint = plan.clone();
        // On first dispatch, verify the pinned role before preparing source work.
        // A resume with durable attempts can reconcile them without loading a model.
        if !detail
            .runs
            .iter()
            .any(|run| run.configuration["meeting_finalization_id"] == plan.id)
        {
            let ready = self.models.readiness(&plan.model).await;
            if !matches!(&ready, Ok(model) if model.verified && model.category == "asr" && model.revision == plan.model_revision)
            {
                plan.failures.push(MeetingTrackFailure {
                    track_id: None,
                    message: ready.err().map_or_else(
                        || "pinned model revision/readiness changed; restore and verify it before resuming".into(),
                        |error| error.to_string(),
                    ),
                });
            }
        }
        if plan.track_ids.is_empty() {
            plan.failures.push(MeetingTrackFailure {
                track_id: None,
                message: "no authoritative source tracks; playback is not a substitute".into(),
            });
        }
        if plan.failures.is_empty() {
            for track_id in plan.track_ids.clone() {
                let mut cancelled = false;
                let result = self
                    .processing
                    .run_meeting(
                        RunProcessingInput {
                            recording_id: id.into(),
                            track_id: track_id.clone(),
                            model: plan.model.clone(),
                            start_ms: 0,
                            duration_ms: None,
                            word_timestamps: false,
                        },
                        &CheckpointAsr {
                            workflow: CheckpointWorkflow::Meeting(&plan.id),
                            revision: &plan.model_revision,
                            tracks: &plan.track_ids,
                            source_sha256: None,
                            saved_run_id: plan
                                .completed
                                .iter()
                                .find(|source| source.track_id == track_id)
                                .map(|source| source.run_id.as_str()),
                        },
                    )
                    .await;
                match result {
                    Ok(run) => {
                        plan.completed.retain(|source| source.track_id != track_id);
                        plan.completed.push(CompletedMeetingTrack {
                            track_id,
                            run_id: run.id,
                        });
                    }
                    Err(error) => {
                        cancelled =
                            matches!(error, crate::processing::ProcessingError::Cancelled(_));
                        plan.failures.push(MeetingTrackFailure {
                            track_id: Some(track_id),
                            message: error.to_string(),
                        });
                    }
                }
                plan.updated_at = now();
                self.save(&checkpoint, &plan).await?;
                checkpoint.clone_from(&plan);
                if cancelled {
                    break;
                }
            }
        }
        let publication = if plan.failures.is_empty() {
            match self
                .processing
                .checkpoint_publication(
                    id,
                    CheckpointWorkflow::Meeting(&plan.id),
                    &plan.track_ids,
                    plan.completed
                        .iter()
                        .map(|source| (source.track_id.as_str(), source.run_id.as_str())),
                )
                .await
            {
                Ok(publication) => publication.and_then(|receipt| receipt.first_initialization),
                Err(error) => {
                    plan.failures.push(MeetingTrackFailure {
                        track_id: None,
                        message: error.to_string(),
                    });
                    None
                }
            }
        } else {
            None
        };
        plan.status = if plan.failures.is_empty() {
            "completed"
        } else {
            "failed"
        }
        .into();
        plan.updated_at = now();
        self.save(&checkpoint, &plan).await?;
        if plan.status == "completed" {
            let plan = self.finish_analysis(plan).await?;
            // Resume can recover first initialization before the final plan checkpoint.
            // Replaying an already completed plan does not schedule provider work.
            drop(lease);
            if let (Some(assistance), Some(candidate_id)) = (&self.assistance, publication) {
                let service = assistance.service.clone();
                let events = assistance.events.clone();
                let completed = plan.clone();
                let background = events.is_some();
                let generate = async move {
                    let ready = service.automatic_enabled(&completed, &candidate_id).await;
                    if matches!(ready, Ok(false)) {
                        return;
                    }
                    let id = completed.recording_id.clone();
                    if let Some(events) = &events {
                        let _ = events.send(AutomaticMeetingEvent::Started(id.clone()));
                    }
                    let result = match ready {
                        Ok(true) => service.after_finalization(&completed, &candidate_id).await,
                        Err(error) => Err(error),
                        Ok(false) => unreachable!(),
                    };
                    if let Err(error) = result {
                        eprintln!("Could not save automatic meeting assistance status: {error}");
                    }
                    if let Some(events) = events {
                        let _ = events.send(AutomaticMeetingEvent::Finished(id));
                    }
                };
                if background {
                    tokio::spawn(generate);
                } else {
                    generate.await;
                }
            }
            Ok(plan)
        } else {
            Err(FinalizeMeetingError::Incomplete {
                recording_id: id.into(),
                report: Box::new(plan),
            })
        }
    }
    /// Whether `restart_recognition` is the way forward for this meeting.
    /// Reads only.
    pub async fn recognition_restart_offer(
        &self,
        recording_id: &str,
    ) -> Result<Option<RecognitionRestartOffer>, RestartRecognitionError> {
        let detail = self
            .queries
            .detail(recording_id)
            .await?
            .ok_or_else(|| RestartRecognitionError::NotFound(recording_id.into()))?;
        let opted_in = Self::read_plan(&detail.recording)?.is_some_and(|plan| {
            plan.status == "completed"
                && plan
                    .speaker_analysis
                    .is_some_and(|recipe| recipe.recognition.is_some())
        });
        let Some(service) = self.analysis.as_ref().filter(|_| opted_in) else {
            return Ok(None);
        };
        Ok(service
            .unfinished_with_changed_references(recording_id)
            .await?
            .map(|analysis_id| RecognitionRestartOffer {
                recording_id: recording_id.into(),
                analysis_id,
            }))
    }
    /// Starts an opted-in meeting's unfinished analysis again with the recipe
    /// and policy saved for it and the references verified now. Nothing calls
    /// this automatically; `finalize` only ever resumes.
    pub async fn restart_recognition(
        &self,
        input: RestartRecognitionInput,
    ) -> Result<crate::analysis::MeetingAnalysis, RestartRecognitionError> {
        let id = input.recording_id.as_str();
        let not_found = || RestartRecognitionError::NotFound(id.into());
        let conflict = |message: &str| RestartRecognitionError::Conflict(message.into());
        let detail = self.queries.detail(id).await?.ok_or_else(not_found)?;
        let plan = Self::read_plan(&detail.recording)?
            .ok_or_else(|| conflict("this recording has no meeting plan"))?;
        // The same ownership order as `finalize`.
        let _lease = self
            .ownership
            .try_acquire(&plan.id)
            .await?
            .ok_or_else(|| conflict("another process is finalizing this recording"))?;
        let detail = self.queries.detail(id).await?.ok_or_else(not_found)?;
        let plan = Self::read_plan(&detail.recording)?
            .filter(|current| current.id == plan.id && current.status == "completed")
            .ok_or_else(|| conflict("this meeting's transcription is not complete"))?;
        let recipe = plan
            .speaker_analysis
            .filter(|recipe| recipe.recognition.is_some())
            .ok_or_else(|| conflict("this meeting did not opt in to recognition"))?;
        let service = self
            .analysis
            .as_ref()
            .ok_or_else(|| conflict("speaker analysis is not configured at this entry point"))?;
        Ok(service
            .restart_pinned(
                input.recording_id.clone(),
                recipe,
                input.expected_analysis_id,
            )
            .await?)
    }
    async fn finish_analysis(
        &self,
        plan: MeetingFinalization,
    ) -> Result<MeetingFinalization, FinalizeMeetingError> {
        if let Some(recipe) = &plan.speaker_analysis {
            let service=self.analysis.as_ref().ok_or_else(||FinalizeMeetingError::Conflict("this saved plan requires speaker analysis; configure the analysis service before resuming".into()))?;
            service
                .analyze_pinned(
                    crate::analysis::AnalyzeMeetingInput {
                        recording_id: plan.recording_id.clone(),
                        matching_policy: None,
                        new_run: false,
                    },
                    Some(recipe.clone()),
                )
                .await
                .map_err(|source| FinalizeMeetingError::Analysis {
                    recording_id: plan.recording_id.clone(),
                    source: Box::new(source),
                })?;
        }
        Ok(plan)
    }
}
