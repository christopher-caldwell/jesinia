//! One confirmed whole-recording deletion, including its related processing
//! and pending transcript preview. Execution still uses the exact review,
//! authorization, prepared fence and native file erasure beneath it.
use super::{
    manifest::ConfirmedFileBinding,
    persistence::{TraceSink, match_request, validate_selection, validate_time},
    *,
};
use crate::{
    LibraryQueries,
    jobs::{OWNERSHIP_PROTOCOL, ProcessingOwnership, ProcessingQueries, RecoveryWrites},
    processing_control::{CONTROL_PROTOCOL, RunControlWrites},
    storage::content::{
        evidence::ContentFactsRevision,
        inventory::{
            ContentInventoryDepth, ContentInventoryQueries, ContentInventorySnapshot,
            InventoryDependency,
        },
    },
    transcripts::{
        CandidateDecision, CandidateState, DecideCandidateError, DecideCandidateInput,
        TranscriptCandidate, TranscriptCandidateQueries, TranscriptDecisionQueries,
        TranscriptDecisionWrites, TranscriptSelectionQueries,
    },
};
use jesinia_domain::ProcessingRun;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
struct PreviewFingerprint {
    id: String,
    base_revision: i64,
    state: CandidateState,
}

impl From<&TranscriptCandidate> for PreviewFingerprint {
    fn from(candidate: &TranscriptCandidate) -> Self {
        Self {
            id: candidate.id.clone(),
            base_revision: candidate.base_revision,
            state: candidate.state,
        }
    }
}

#[derive(Serialize)]
struct StableTarget<'a> {
    detail: &'a crate::RecordingDetail,
    inventory: &'a ContentInventorySnapshot,
}

struct DeletionObservation {
    detail: crate::RecordingDetail,
    running: Vec<ProcessingRun>,
    preview: Option<TranscriptCandidate>,
    inventory: ContentInventorySnapshot,
}

pub struct ReviewRecordingDeletionInput {
    pub recording_id: String,
    pub library: OwnedAudioScope,
    pub at_ms: i64,
}

#[derive(Serialize)]
pub struct RecordingDeletionReview {
    pub recording_id: String,
    pub review_id: Uuid,
    pub operation_id: Uuid,
    pub stops_running_runs: usize,
    pub discards_preview: bool,
    pub report: Box<ContentRemovalReviewReport>,
    #[serde(skip)]
    selection: ContentRemovalReviewSelection,
    #[serde(skip)]
    planned_run_ids: BTreeSet<String>,
    #[serde(skip)]
    planned_preview: Option<PreviewFingerprint>,
    #[serde(skip)]
    target_signature: [u8; 32],
    #[serde(skip)]
    confirmed_files: ConfirmedFileBinding,
}

impl RecordingDeletionReview {
    /// The exact pending candidate this confirmation was allowed to discard.
    pub fn planned_preview_id(&self) -> Option<&str> {
        self.planned_preview
            .as_ref()
            .map(|preview| preview.id.as_str())
    }
}

pub enum RecordingDeletionReviewOutcome {
    Ready(Box<RecordingDeletionReview>),
    Blocked {
        report: Box<ContentRemovalReviewReport>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecordingDeletionPending {
    pub operation_id: Uuid,
    pub recording_id: String,
    pub stopping_runs: usize,
    pub waiting_for_recording_work: bool,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RecordingDeletionOutcome {
    Deleted(TranscriptDeletionReceipt),
    Stopping(RecordingDeletionPending),
    Blocked {
        report: Box<ContentRemovalReviewReport>,
    },
}

/// Progress of the cancellable wait and final preflight before destructive execution.
pub enum RecordingDeletionPrepareOutcome {
    Waiting(RecordingDeletionPending),
    Ready,
    Blocked {
        report: Box<ContentRemovalReviewReport>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum RecordingDeletionError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Capability(#[from] CapabilityError),
    #[error(transparent)]
    Planning(#[from] ReviewContentRemovalError),
    #[error(transparent)]
    Review(#[from] ContentRemovalReviewPersistenceError),
    #[error(transparent)]
    Delete(#[from] DeleteTranscriptError),
    #[error(transparent)]
    Decision(#[from] DecideCandidateError),
    #[error("recording not found")]
    NotFound,
    #[error("recording deletion requires an owned native capture")]
    Unsupported,
    #[error("recording or its related work changed after review; review deletion again")]
    StaleConfirmation,
    #[error("related processing is active and cannot be stopped safely")]
    ActiveWorkNotStoppable,
}

enum StopWait {
    Complete,
    Waiting(usize),
}

enum DeletionPreflight {
    Ready {
        report: Box<ContentRemovalReviewReport>,
        files: Option<ConfirmedFileBinding>,
    },
    Blocked(Box<ContentRemovalReviewReport>),
}

pub struct RecordingDeletionService<S> {
    removal: ContentRemovalReviewService<S>,
    processing: Arc<dyn ProcessingOwnership>,
}

impl<S> RecordingDeletionService<S>
where
    S: TranscriptDeletionStore
        + ContentInventoryQueries
        + LibraryQueries
        + ProcessingQueries
        + RunControlWrites
        + RecoveryWrites
        + TranscriptDecisionQueries
        + TranscriptDecisionWrites
        + 'static,
{
    pub fn new(
        removal: ContentRemovalReviewService<S>,
        processing: Arc<dyn ProcessingOwnership>,
    ) -> Self {
        Self {
            removal,
            processing,
        }
    }

    pub async fn review(
        &self,
        input: ReviewRecordingDeletionInput,
    ) -> Result<RecordingDeletionReviewOutcome, RecordingDeletionError> {
        validate_recording_id(&input.recording_id)?;
        if input.at_ms < 0 {
            return Err(ValidationError("review time must be nonnegative".into()).into());
        }
        self.removal.verify_library(&input.library).await?;
        let observed = self.observe(&input.recording_id).await?;
        if self.removal.cannot_delete(&input.recording_id).await? {
            return Err(RecordingDeletionError::Unsupported);
        }
        let planned_run_ids: BTreeSet<String> =
            observed.running.iter().map(|run| run.id.clone()).collect();
        let (report, confirmed_files) = match self
            .preflight(
                &input.recording_id,
                &input.library,
                true,
                true,
                &planned_run_ids,
            )
            .await?
        {
            DeletionPreflight::Ready { report, files } => (
                report,
                files.ok_or(RecordingDeletionError::StaleConfirmation)?,
            ),
            DeletionPreflight::Blocked(report) => {
                return Ok(RecordingDeletionReviewOutcome::Blocked { report });
            }
        };
        if observed.running.iter().any(|run| {
            run.configuration["ownership_protocol"] != OWNERSHIP_PROTOCOL
                || run.configuration["control_protocol"] != CONTROL_PROTOCOL
        }) {
            let mut report = report;
            let blocker =
                ContentRemovalReviewBlocker::Dependency(InventoryDependency::RunningProcessing);
            if !report.blockers.contains(&blocker) {
                report.blockers.push(blocker);
            }
            return Ok(RecordingDeletionReviewOutcome::Blocked { report });
        }
        let planned_preview = observed.preview.as_ref().map(PreviewFingerprint::from);
        let target_signature =
            self.signature(&observed, &planned_run_ids, planned_preview.is_some());
        let selection = ContentRemovalReviewSelection {
            key: ContentRemovalReviewKey {
                id: Uuid::new_v4(),
                recording_id: input.recording_id.clone(),
                scope: ContentInventoryScope::WholeRecording,
            },
            library: input.library,
        };
        Ok(RecordingDeletionReviewOutcome::Ready(Box::new(
            RecordingDeletionReview {
                recording_id: input.recording_id,
                review_id: selection.key.id,
                operation_id: Uuid::new_v4(),
                stops_running_runs: planned_run_ids.len(),
                discards_preview: planned_preview.is_some(),
                report,
                selection,
                planned_run_ids,
                planned_preview,
                target_signature,
                confirmed_files,
            },
        )))
    }

    /// Cancellable waiting and file preflight. Repeated calls while related
    /// work holds its lease avoid file hashing and only stop/wait and validate
    /// the database scope. Final file hashing happens once work is idle.
    pub async fn prepare(
        &self,
        reviewed: &RecordingDeletionReview,
        at_ms: i64,
    ) -> Result<RecordingDeletionPrepareOutcome, RecordingDeletionError> {
        if at_ms < 0 {
            return Err(ValidationError("confirmation time must be nonnegative".into()).into());
        }
        if self.started_selection(reviewed).await?.is_some() {
            return Ok(RecordingDeletionPrepareOutcome::Ready);
        }
        self.validate_confirmation(reviewed).await?;
        match self
            .preflight(
                &reviewed.recording_id,
                &reviewed.selection.library,
                false,
                false,
                &reviewed.planned_run_ids,
            )
            .await?
        {
            DeletionPreflight::Ready { .. } => {}
            DeletionPreflight::Blocked(report) => {
                if confirmation_is_stale(&report) {
                    return Err(RecordingDeletionError::StaleConfirmation);
                }
                return Ok(RecordingDeletionPrepareOutcome::Blocked { report });
            }
        }
        loop {
            if let StopWait::Waiting(stopping_runs) =
                self.stop_related_work(reviewed, at_ms).await?
            {
                return Ok(RecordingDeletionPrepareOutcome::Waiting(
                    RecordingDeletionPending {
                        operation_id: reviewed.operation_id,
                        recording_id: reviewed.recording_id.clone(),
                        stopping_runs,
                        waiting_for_recording_work: false,
                    },
                ));
            }
            let current = self.validate_confirmation(reviewed).await?;
            if current.running.is_empty() {
                break;
            }
        }
        match self
            .preflight(
                &reviewed.recording_id,
                &reviewed.selection.library,
                true,
                true,
                &BTreeSet::new(),
            )
            .await?
        {
            DeletionPreflight::Ready { files, .. } => {
                let files = files.ok_or(RecordingDeletionError::StaleConfirmation)?;
                if !reviewed
                    .confirmed_files
                    .matches_binding(&files, &reviewed.planned_run_ids)
                {
                    return Err(RecordingDeletionError::StaleConfirmation);
                }
                Ok(RecordingDeletionPrepareOutcome::Ready)
            }
            DeletionPreflight::Blocked(report) => {
                if confirmation_is_stale(&report) {
                    return Err(RecordingDeletionError::StaleConfirmation);
                }
                Ok(RecordingDeletionPrepareOutcome::Blocked { report })
            }
        }
    }

    /// Irreversible execution after the caller has committed its atomic guard.
    /// The guarded save still rechecks file binding and database freshness.
    pub async fn execute_confirmed(
        &self,
        reviewed: &RecordingDeletionReview,
        at_ms: i64,
    ) -> Result<RecordingDeletionOutcome, RecordingDeletionError> {
        if at_ms < 0 {
            return Err(ValidationError("confirmation time must be nonnegative".into()).into());
        }
        if let Some(selected) = self.started_selection(reviewed).await? {
            return self
                .run_deletion(selected, at_ms, &reviewed.recording_id)
                .await;
        }
        let observed = self.validate_confirmation(reviewed).await?;
        if !observed.running.is_empty() {
            return Err(RecordingDeletionError::StaleConfirmation);
        }
        match self
            .preflight(
                &reviewed.recording_id,
                &reviewed.selection.library,
                false,
                false,
                &BTreeSet::new(),
            )
            .await?
        {
            DeletionPreflight::Ready { .. } => {}
            DeletionPreflight::Blocked(report) => {
                if confirmation_is_stale(&report) {
                    return Err(RecordingDeletionError::StaleConfirmation);
                }
                return Ok(RecordingDeletionOutcome::Blocked { report });
            }
        }
        self.discard_preview(reviewed).await?;
        let receipt = match self.save_confirmed(reviewed, at_ms).await? {
            SaveContentRemovalReviewOutcome::Saved(receipt) => receipt,
            SaveContentRemovalReviewOutcome::Blocked(report) => {
                return Ok(RecordingDeletionOutcome::Blocked { report });
            }
        };
        let selected = ContentRemovalIntentSelection {
            operation_id: reviewed.operation_id,
            review: reviewed.selection.clone(),
            expected_revision: receipt.revision,
        };
        self.run_deletion(selected, at_ms, &reviewed.recording_id)
            .await
    }

    async fn started_selection(
        &self,
        reviewed: &RecordingDeletionReview,
    ) -> Result<Option<ContentRemovalIntentSelection>, RecordingDeletionError> {
        let selected = ContentRemovalIntentSelection {
            operation_id: reviewed.operation_id,
            review: reviewed.selection.clone(),
            expected_revision: 0,
        };
        if self
            .removal
            .store
            .transcript_deletion_receipt(reviewed.operation_id)
            .await?
            .is_some()
            || self
                .removal
                .store
                .saved_content_removal_intent(reviewed.operation_id)
                .await?
                .is_some()
        {
            return Ok(Some(selected));
        }
        if let Some(saved) = ContentRemovalReviewQueries::saved_content_removal_review(
            &*self.removal.store,
            reviewed.review_id,
        )
        .await?
            && saved.selection.key == reviewed.selection.key
            && saved.selection.library == reviewed.selection.library
        {
            return Ok(Some(ContentRemovalIntentSelection {
                operation_id: reviewed.operation_id,
                review: reviewed.selection.clone(),
                expected_revision: saved.receipt.revision,
            }));
        }
        Ok(None)
    }

    pub async fn confirm(
        &self,
        reviewed: &RecordingDeletionReview,
        at_ms: i64,
    ) -> Result<RecordingDeletionOutcome, RecordingDeletionError> {
        if at_ms < 0 {
            return Err(ValidationError("confirmation time must be nonnegative".into()).into());
        }
        let selected = ContentRemovalIntentSelection {
            operation_id: reviewed.operation_id,
            review: reviewed.selection.clone(),
            expected_revision: 0,
        };
        if self
            .removal
            .store
            .transcript_deletion_receipt(reviewed.operation_id)
            .await?
            .is_some()
            || self
                .removal
                .store
                .saved_content_removal_intent(reviewed.operation_id)
                .await?
                .is_some()
        {
            return self
                .run_deletion(selected, at_ms, &reviewed.recording_id)
                .await;
        }
        if let Some(saved) = ContentRemovalReviewQueries::saved_content_removal_review(
            &*self.removal.store,
            reviewed.review_id,
        )
        .await?
            && saved.selection.key == reviewed.selection.key
            && saved.selection.library == reviewed.selection.library
        {
            let selected = ContentRemovalIntentSelection {
                operation_id: reviewed.operation_id,
                review: reviewed.selection.clone(),
                expected_revision: saved.receipt.revision,
            };
            return self
                .run_deletion(selected, at_ms, &reviewed.recording_id)
                .await;
        }

        self.validate_confirmation(reviewed).await?;
        match self
            .preflight(
                &reviewed.recording_id,
                &reviewed.selection.library,
                false,
                true,
                &reviewed.planned_run_ids,
            )
            .await?
        {
            DeletionPreflight::Ready { files, .. } => {
                let files = files.ok_or(RecordingDeletionError::StaleConfirmation)?;
                if !reviewed
                    .confirmed_files
                    .matches_binding(&files, &reviewed.planned_run_ids)
                {
                    return Err(RecordingDeletionError::StaleConfirmation);
                }
            }
            DeletionPreflight::Blocked(report) => {
                if confirmation_is_stale(&report) {
                    return Err(RecordingDeletionError::StaleConfirmation);
                }
                return Ok(RecordingDeletionOutcome::Blocked { report });
            }
        }

        loop {
            if let StopWait::Waiting(stopping_runs) =
                self.stop_related_work(reviewed, at_ms).await?
            {
                return Ok(RecordingDeletionOutcome::Stopping(
                    RecordingDeletionPending {
                        operation_id: reviewed.operation_id,
                        recording_id: reviewed.recording_id.clone(),
                        stopping_runs,
                        waiting_for_recording_work: false,
                    },
                ));
            }
            let current = self.validate_confirmation(reviewed).await?;
            if current.running.is_empty() {
                break;
            }
        }

        // Recheck files and all other blockers only after active work is idle.
        // Planned run scratch may now be present, but stable original files and
        // references must still match the reviewed binding.
        match self
            .preflight(
                &reviewed.recording_id,
                &reviewed.selection.library,
                true,
                true,
                &BTreeSet::new(),
            )
            .await?
        {
            DeletionPreflight::Ready { files, .. } => {
                let files = files.ok_or(RecordingDeletionError::StaleConfirmation)?;
                if !reviewed
                    .confirmed_files
                    .matches_binding(&files, &reviewed.planned_run_ids)
                {
                    return Err(RecordingDeletionError::StaleConfirmation);
                }
            }
            DeletionPreflight::Blocked(report) => {
                if confirmation_is_stale(&report) {
                    return Err(RecordingDeletionError::StaleConfirmation);
                }
                return Ok(RecordingDeletionOutcome::Blocked { report });
            }
        }
        self.discard_preview(reviewed).await?;

        let receipt = match self.save_confirmed(reviewed, at_ms).await? {
            SaveContentRemovalReviewOutcome::Saved(receipt) => receipt,
            SaveContentRemovalReviewOutcome::Blocked(report) => {
                return Ok(RecordingDeletionOutcome::Blocked { report });
            }
        };
        let selected = ContentRemovalIntentSelection {
            operation_id: reviewed.operation_id,
            review: reviewed.selection.clone(),
            expected_revision: receipt.revision,
        };
        self.run_deletion(selected, at_ms, &reviewed.recording_id)
            .await
    }

    async fn preflight(
        &self,
        recording_id: &str,
        library: &OwnedAudioScope,
        provision_marker: bool,
        inspect_files: bool,
        planned_runs: &BTreeSet<String>,
    ) -> Result<DeletionPreflight, RecordingDeletionError> {
        let planning = ReviewContentRemovalInput {
            recording_id: recording_id.to_owned(),
            scope: ContentInventoryScope::WholeRecording,
            library: library.clone(),
        };
        let mut outcome = self
            .removal
            .planner
            .inspect_deletion_preflight(planning.clone(), inspect_files, planned_runs)
            .await?;
        if provision_marker
            && matches!(
                &outcome,
                ContentRemovalReviewOutcome::Blocked(report)
                    if report.blockers == [ContentRemovalReviewBlocker::OwnershipUncertain]
            )
        {
            self.removal
                .ownership
                .provision_storage_marker(library)
                .await
                .map_err(ContentRemovalReviewPersistenceError::Ownership)?;
            outcome = self
                .removal
                .planner
                .inspect_deletion_preflight(planning, inspect_files, planned_runs)
                .await?;
        }
        Ok(match outcome {
            ContentRemovalReviewOutcome::Reviewed {
                report,
                continuation,
            } => DeletionPreflight::Ready {
                report: Box::new(report),
                files: continuation,
            },
            ContentRemovalReviewOutcome::Blocked(report) => {
                DeletionPreflight::Blocked(Box::new(report))
            }
        })
    }

    async fn observe(
        &self,
        recording_id: &str,
    ) -> Result<DeletionObservation, RecordingDeletionError> {
        observe_store(&*self.removal.store, recording_id)
            .await?
            .ok_or(RecordingDeletionError::NotFound)
    }

    fn signature(
        &self,
        observed: &DeletionObservation,
        planned_run_ids: &BTreeSet<String>,
        preview_planned: bool,
    ) -> [u8; 32] {
        stable_signature(observed, planned_run_ids, preview_planned)
    }

    async fn validate_confirmation(
        &self,
        reviewed: &RecordingDeletionReview,
    ) -> Result<DeletionObservation, RecordingDeletionError> {
        self.removal
            .verify_library(&reviewed.selection.library)
            .await?;
        let observed = self
            .observe(&reviewed.recording_id)
            .await
            .map_err(|error| match error {
                RecordingDeletionError::NotFound => RecordingDeletionError::StaleConfirmation,
                other => other,
            })?;
        if observed
            .running
            .iter()
            .any(|run| !reviewed.planned_run_ids.contains(&run.id))
        {
            return Err(RecordingDeletionError::StaleConfirmation);
        }
        if let Some(current) = observed.preview.as_ref().map(PreviewFingerprint::from)
            && Some(current) != reviewed.planned_preview
        {
            return Err(RecordingDeletionError::StaleConfirmation);
        }
        if self.signature(
            &observed,
            &reviewed.planned_run_ids,
            reviewed.planned_preview.is_some(),
        ) != reviewed.target_signature
        {
            return Err(RecordingDeletionError::StaleConfirmation);
        }
        Ok(observed)
    }

    async fn stop_related_work(
        &self,
        reviewed: &RecordingDeletionReview,
        at_ms: i64,
    ) -> Result<StopWait, RecordingDeletionError> {
        let timestamp = timestamp(at_ms)?;
        let mut waiting = 0usize;
        for id in &reviewed.planned_run_ids {
            let Some(run) = ProcessingQueries::run(&*self.removal.store, id).await? else {
                continue;
            };
            if run.status == "running" {
                let lease = self.processing.try_acquire(id).await?;
                if lease.is_some() {
                    if run.configuration["ownership_protocol"] != OWNERSHIP_PROTOCOL {
                        return Err(RecordingDeletionError::ActiveWorkNotStoppable);
                    }
                    let mut interrupted = run.clone();
                    interrupted.status = "interrupted".into();
                    interrupted.completed_at = Some(timestamp.clone());
                    interrupted.error = Some(
                        "Recording deletion stopped abandoned processing; original audio retained until deletion."
                            .into(),
                    );
                    interrupted.configuration["recovery"] = serde_json::json!({
                        "reason": "recording_deletion_owner_absent",
                        "recovered_at": timestamp,
                        "protocol": OWNERSHIP_PROTOCOL,
                    });
                    let changed =
                        RecoveryWrites::interrupt(&*self.removal.store, &interrupted).await?;
                    drop(lease);
                    if !changed {
                        waiting += 1;
                    }
                } else {
                    if run.configuration["control_protocol"] != CONTROL_PROTOCOL {
                        return Err(RecordingDeletionError::ActiveWorkNotStoppable);
                    }
                    RunControlWrites::request_cancellation(&*self.removal.store, id, &timestamp)
                        .await?;
                    waiting += 1;
                }
            } else {
                let lease = self.processing.try_acquire(id).await?;
                if lease.is_none() {
                    waiting += 1;
                }
                drop(lease);
            }
        }
        Ok(if waiting > 0 {
            StopWait::Waiting(waiting)
        } else {
            StopWait::Complete
        })
    }

    async fn discard_preview(
        &self,
        reviewed: &RecordingDeletionReview,
    ) -> Result<(), RecordingDeletionError> {
        let Some(planned) = &reviewed.planned_preview else {
            return Ok(());
        };
        let Some(candidate) = TranscriptCandidateQueries::transcript_candidate(
            &*self.removal.store,
            &reviewed.recording_id,
        )
        .await?
        else {
            return Ok(());
        };
        if PreviewFingerprint::from(&candidate) != *planned {
            return Err(RecordingDeletionError::StaleConfirmation);
        }
        let selection = TranscriptSelectionQueries::transcript_selection(
            &*self.removal.store,
            &reviewed.recording_id,
        )
        .await?
        .ok_or(RecordingDeletionError::StaleConfirmation)?;
        match TranscriptDecisionWrites::decide_candidate(
            &*self.removal.store,
            &DecideCandidateInput {
                recording_id: reviewed.recording_id.clone(),
                candidate_id: planned.id.clone(),
                expected_revision: selection.revision,
                decision: CandidateDecision::Discard,
            },
        )
        .await
        {
            Ok(_) => Ok(()),
            Err(
                DecideCandidateError::CandidateChanged
                | DecideCandidateError::RevisionConflict { .. }
                | DecideCandidateError::AlreadyDecided
                | DecideCandidateError::NotFound
                | DecideCandidateError::Ineligible(_),
            ) => Err(RecordingDeletionError::StaleConfirmation),
            Err(DecideCandidateError::Persistence(error)) => Err(error.into()),
        }
    }

    async fn save_confirmed(
        &self,
        reviewed: &RecordingDeletionReview,
        at_ms: i64,
    ) -> Result<SaveContentRemovalReviewOutcome, RecordingDeletionError> {
        let input = SaveContentRemovalReviewInput {
            selection: reviewed.selection.clone(),
            markers: ReviewMarkerProvision::ProvisionStorageMarker,
            at_ms,
        };
        validate_selection(&input.selection)?;
        validate_time(at_ms)?;
        self.removal
            .verify_library(&input.selection.library)
            .await?;
        if let Some(saved) = self
            .removal
            .store
            .saved_content_removal_review(input.selection.key.id)
            .await?
        {
            return Ok(SaveContentRemovalReviewOutcome::Saved(match_request(
                saved,
                &input.selection,
            )?));
        }
        let planning = ReviewContentRemovalInput {
            recording_id: input.selection.key.recording_id.clone(),
            scope: ContentInventoryScope::WholeRecording,
            library: input.selection.library.clone(),
        };
        let selection = input.selection.clone();
        let confirmed = reviewed.confirmed_files.clone();
        let expected_signature = reviewed.target_signature;
        let preview_planned = reviewed.planned_preview.is_some();
        let planned = reviewed.planned_run_ids.clone();
        let store = self.removal.store.clone();
        let worker = ContentRemovalReviewService::new(
            store.clone(),
            self.removal.planner.clone(),
            self.removal.ownership.clone(),
        );
        let trace_worker = TraceSink::default();
        let outcome = self
            .removal
            .planner
            .with_review(planning, move |held| {
                Box::pin(async move {
                    if !confirmed.matches(held.manifest(), &planned) {
                        return Err(ContentRemovalReviewPersistenceError::StaleEvidence);
                    }
                    let Some(observed) = observe_store(&*store, &selection.key.recording_id)
                        .await
                        .map_err(ContentRemovalReviewPersistenceError::Persistence)?
                    else {
                        return Err(ContentRemovalReviewPersistenceError::StaleEvidence);
                    };
                    if !observed.running.is_empty()
                        || observed.preview.is_some()
                        || stable_signature(&observed, &planned, preview_planned)
                            != expected_signature
                    {
                        return Err(ContentRemovalReviewPersistenceError::StaleEvidence);
                    }
                    worker
                        .save_held(held, &selection, at_ms, &trace_worker)
                        .await
                })
            })
            .await;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(ReviewContentRemovalError::NotFound) => {
                return Err(ContentRemovalReviewPersistenceError::NotFound.into());
            }
            Err(ReviewContentRemovalError::ScopeChanged) => {
                return Err(ContentRemovalReviewPersistenceError::ScopeChanged.into());
            }
            Err(ReviewContentRemovalError::Persistence(error)) => return Err(error.into()),
            Err(ReviewContentRemovalError::Invalid(error)) => return Err(error.into()),
            Err(error) => return Err(ContentRemovalReviewPersistenceError::Planning(error).into()),
        };
        match outcome {
            ContentRemovalReviewOutcome::Blocked(report) => {
                if confirmation_is_stale(&report) {
                    Err(RecordingDeletionError::StaleConfirmation)
                } else {
                    Ok(SaveContentRemovalReviewOutcome::Blocked(Box::new(report)))
                }
            }
            ContentRemovalReviewOutcome::Reviewed { continuation, .. } => match continuation {
                Ok(receipt) => Ok(SaveContentRemovalReviewOutcome::Saved(receipt)),
                Err(ContentRemovalReviewPersistenceError::StaleEvidence) => {
                    Err(RecordingDeletionError::StaleConfirmation)
                }
                Err(error) => Err(error.into()),
            },
        }
    }

    async fn run_deletion(
        &self,
        selected: ContentRemovalIntentSelection,
        at_ms: i64,
        recording_id: &str,
    ) -> Result<RecordingDeletionOutcome, RecordingDeletionError> {
        let operation_id = selected.operation_id;
        match self.removal.delete_content(selected, at_ms).await {
            Ok(DeleteTranscriptOutcome::Deleted(receipt)) => {
                Ok(RecordingDeletionOutcome::Deleted(receipt))
            }
            Ok(DeleteTranscriptOutcome::Blocked { review }) => {
                Ok(RecordingDeletionOutcome::Blocked { report: review })
            }
            Err(DeleteTranscriptError::Busy)
            | Err(DeleteTranscriptError::Intent(ContentRemovalIntentError::RecordingWorkBusy)) => {
                Ok(RecordingDeletionOutcome::Stopping(
                    RecordingDeletionPending {
                        operation_id,
                        recording_id: recording_id.to_owned(),
                        stopping_runs: 0,
                        waiting_for_recording_work: true,
                    },
                ))
            }
            Err(error) => Err(error.into()),
        }
    }
}

async fn observe_store<S>(
    store: &S,
    recording_id: &str,
) -> Result<Option<DeletionObservation>, PersistenceError>
where
    S: LibraryQueries + ProcessingQueries + TranscriptCandidateQueries + ContentInventoryQueries,
{
    let Some(detail) = LibraryQueries::detail(store, recording_id).await? else {
        return Ok(None);
    };
    let running = ProcessingQueries::pending_runs(store)
        .await?
        .into_iter()
        .filter(|run| run.recording_id == recording_id)
        .collect();
    let preview = TranscriptCandidateQueries::transcript_candidate(store, recording_id).await?;
    let Some(inventory) = ContentInventoryQueries::recording_content_inventory(
        store,
        recording_id,
        ContentInventoryDepth::Complete,
    )
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(DeletionObservation {
        detail,
        running,
        preview,
        inventory,
    }))
}

fn stable_signature(
    observed: &DeletionObservation,
    planned_run_ids: &BTreeSet<String>,
    preview_planned: bool,
) -> [u8; 32] {
    let mut detail = observed.detail.clone();
    detail.runs.retain(|run| !planned_run_ids.contains(&run.id));
    let mut inventory = observed.inventory.clone();
    inventory.observed_revision = ContentFactsRevision {
        policy: 0,
        evidence: 0,
    };
    inventory.runs.activity_recorded = false;
    inventory.runs.failed_or_interrupted = 0;
    if preview_planned && observed.preview.is_some() {
        // Confirm only the planned discard: a pending candidate becomes one
        // recorded discard decision and its source rows disappear.
        inventory.transcript.candidate_reserved = false;
        inventory.transcript.candidate_sources = 0;
        inventory.transcript.candidate_attempt_slots = 0;
        inventory.transcript.candidate_decisions =
            inventory.transcript.candidate_decisions.saturating_add(1);
    }
    let bytes = serde_json::to_vec(&StableTarget {
        detail: &detail,
        inventory: &inventory,
    })
    .expect("stable deletion scope is serializable");
    Sha256::digest(bytes).into()
}

fn confirmation_is_stale(report: &ContentRemovalReviewReport) -> bool {
    report.blockers.iter().any(|blocker| {
        matches!(
            blocker,
            ContentRemovalReviewBlocker::SourceCoverage(CaptureInventoryStatus::Observed)
                | ContentRemovalReviewBlocker::ChangedFilesOrReferences
                | ContentRemovalReviewBlocker::StaleDatabase
        )
    })
}

fn timestamp(at_ms: i64) -> Result<String, RecordingDeletionError> {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at_ms)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .ok_or_else(|| ValidationError("deletion time is out of range".into()).into())
}
