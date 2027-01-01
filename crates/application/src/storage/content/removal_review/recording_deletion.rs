//! One confirmed whole-recording deletion, including its related processing
//! and pending transcript preview. Execution still uses the exact review,
//! authorization, prepared fence and native file erasure beneath it.
use super::*;
use crate::{
    LibraryQueries,
    jobs::{OWNERSHIP_PROTOCOL, ProcessingOwnership, ProcessingQueries, RecoveryWrites},
    processing_control::{CONTROL_PROTOCOL, RunControlWrites},
    storage::content::inventory::{
        ContentInventoryDepth, ContentInventoryQueries, InventoryDependency,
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
    protected: bool,
    linked_enrollment: bool,
    unresolved_enrollment: bool,
}

struct DeletionObservation {
    detail: crate::RecordingDetail,
    running: Vec<ProcessingRun>,
    preview: Option<TranscriptCandidate>,
    protected: bool,
    linked_enrollment: bool,
    unresolved_enrollment: bool,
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
}

pub enum RecordingDeletionReviewOutcome {
    Ready(RecordingDeletionReview),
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
    Ready(Box<ContentRemovalReviewReport>),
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
        let report = match self
            .preflight(&input.recording_id, &input.library, true, true)
            .await?
        {
            DeletionPreflight::Ready(report) => report,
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
        let planned_run_ids: BTreeSet<String> =
            observed.running.iter().map(|run| run.id.clone()).collect();
        let planned_preview = observed.preview.as_ref().map(PreviewFingerprint::from);
        let target_signature = self.signature(&observed, &planned_run_ids)?;
        let selection = ContentRemovalReviewSelection {
            key: ContentRemovalReviewKey {
                id: Uuid::new_v4(),
                recording_id: input.recording_id.clone(),
                scope: ContentInventoryScope::WholeRecording,
            },
            library: input.library,
        };
        Ok(RecordingDeletionReviewOutcome::Ready(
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
            },
        ))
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
                false,
            )
            .await?
        {
            DeletionPreflight::Ready(_) => {}
            DeletionPreflight::Blocked(report) => {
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
        match self
            .preflight(
                &reviewed.recording_id,
                &reviewed.selection.library,
                true,
                true,
            )
            .await?
        {
            DeletionPreflight::Ready(_) => {}
            DeletionPreflight::Blocked(report) => {
                return Ok(RecordingDeletionOutcome::Blocked { report });
            }
        }
        self.discard_preview(reviewed).await?;

        let receipt = match self
            .removal
            .save(SaveContentRemovalReviewInput {
                selection: reviewed.selection.clone(),
                markers: ReviewMarkerProvision::ProvisionStorageMarker,
                at_ms,
            })
            .await?
        {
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
    ) -> Result<DeletionPreflight, RecordingDeletionError> {
        let planning = ReviewContentRemovalInput {
            recording_id: recording_id.to_owned(),
            scope: ContentInventoryScope::WholeRecording,
            library: library.clone(),
        };
        let mut outcome = self
            .removal
            .planner
            .inspect_deletion_preflight(planning.clone(), inspect_files)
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
                .inspect_deletion_preflight(planning, inspect_files)
                .await?;
        }
        Ok(match outcome {
            ContentRemovalReviewOutcome::Reviewed { report, .. } => {
                DeletionPreflight::Ready(Box::new(report))
            }
            ContentRemovalReviewOutcome::Blocked(report) => {
                DeletionPreflight::Blocked(Box::new(report))
            }
        })
    }

    async fn observe(
        &self,
        recording_id: &str,
    ) -> Result<DeletionObservation, RecordingDeletionError> {
        let detail = LibraryQueries::detail(&*self.removal.store, recording_id)
            .await?
            .ok_or(RecordingDeletionError::NotFound)?;
        let running = ProcessingQueries::pending_runs(&*self.removal.store)
            .await?
            .into_iter()
            .filter(|run| run.recording_id == recording_id)
            .collect();
        let preview =
            TranscriptCandidateQueries::transcript_candidate(&*self.removal.store, recording_id)
                .await?;
        let inventory = ContentInventoryQueries::recording_content_inventory(
            &*self.removal.store,
            recording_id,
            ContentInventoryDepth::Quick,
        )
        .await?
        .ok_or(RecordingDeletionError::NotFound)?;
        Ok(DeletionObservation {
            detail,
            running,
            preview,
            protected: inventory.protected,
            linked_enrollment: inventory.linked_enrollment,
            unresolved_enrollment: inventory.unresolved_enrollment,
        })
    }

    fn signature(
        &self,
        observed: &DeletionObservation,
        planned_run_ids: &BTreeSet<String>,
    ) -> Result<[u8; 32], RecordingDeletionError> {
        let mut detail = observed.detail.clone();
        detail.runs.retain(|run| !planned_run_ids.contains(&run.id));
        let bytes = serde_json::to_vec(&StableTarget {
            detail: &detail,
            protected: observed.protected,
            linked_enrollment: observed.linked_enrollment,
            unresolved_enrollment: observed.unresolved_enrollment,
        })
        .map_err(PersistenceError::new)?;
        Ok(Sha256::digest(bytes).into())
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
        if self.signature(&observed, &reviewed.planned_run_ids)? != reviewed.target_signature {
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
            DecideCandidateInput {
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

fn timestamp(at_ms: i64) -> Result<String, RecordingDeletionError> {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at_ms)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .ok_or_else(|| ValidationError("deletion time is out of range".into()).into())
}
