//! Runs one confirmed bulk approval, one recording at a time, through the
//! carry guard and the ordinary single-recording deletion. It never resumes:
//! an interrupted recording is finished or cancelled on its own.
use super::*;
use crate::PersistenceError;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

/// What the person confirmed. It must repeat the approval's library, IDs and
/// each recording's listed record exactly, in order.
pub struct BulkDeletionConfirmation {
    pub confirmed: bool,
    pub library: OwnedAudioScope,
    pub shown: Vec<BulkDeletionRequest>,
}

/// Stops one execution. It cannot be withdrawn once requested.
#[derive(Default)]
pub struct BulkDeletionCancellation(AtomicBool);

impl BulkDeletionCancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Why nothing was deleted or reserved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BulkExecutionRefusal {
    #[error("the deletion was not confirmed")]
    NotConfirmed,
    #[error("the review is incomplete, blocked or cancelled")]
    NotFullyReviewed,
    #[error("the confirmation does not match the reviewed set and library")]
    Mismatched,
    #[error("could not verify the library: {0}")]
    Library(String),
    #[error("an operation ID in this set was already used")]
    OperationUsed { recording_id: String },
    #[error("a reviewed recording changed")]
    Item {
        recording_id: String,
        reason: CarryRefusal,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkDeletionFailure {
    /// The approval could not be carried to this recording.
    Approval(CarryRefusal),
    /// The ordinary deletion refused it.
    Blocked(Vec<ContentRemovalReviewBlocker>),
    Deletion(String),
}

#[derive(Clone)]
pub enum BulkDeletionOutcome {
    Completed(TranscriptDeletionReceipt),
    /// Not deleted, and this run left nothing pending for it.
    Failed(BulkDeletionFailure),
    /// A deletion is or may be pending, possibly with files already erased.
    /// Finish or cancel it with this selection on that recording alone.
    NeedsRecovery {
        selection: ContentRemovalIntentSelection,
        failure: BulkDeletionFailure,
    },
    /// Never dispatched.
    Untouched,
}

pub struct BulkDeletionResult {
    pub recording_id: String,
    pub outcome: BulkDeletionOutcome,
}

pub struct BulkDeletionReport {
    /// Every approved recording, in the approved order.
    pub items: Vec<BulkDeletionResult>,
    /// Cancellation was seen before the set finished.
    pub cancelled: bool,
    /// Unused receipts that could not be cancelled. They are unconfirmed.
    pub unretired: Vec<Uuid>,
}

impl<S: TranscriptDeletionStore + 'static> BulkDeletionReviewService<S> {
    /// Takes the approval, so it can be used once. All of it is checked before
    /// the first deletion, and each recording again right before its own. The
    /// first failure, error or cancellation leaves the rest untouched. A deletion
    /// already dispatched runs to its own end. Whatever happens, the
    /// approval's receipts are retired.
    pub async fn execute(
        &self,
        approval: BulkDeletionReview,
        confirmation: BulkDeletionConfirmation,
        at_ms: i64,
        cancel: &BulkDeletionCancellation,
    ) -> Result<BulkDeletionReport, BulkExecutionRefusal> {
        let report = match self.admit(&approval, confirmation, at_ms, cancel).await {
            Ok(()) => Ok(self.run(&approval, at_ms, cancel).await),
            Err(refusal) => Err(refusal),
        };
        let retired = self.cancel(&approval, at_ms).await;
        report.map(|mut report| {
            report.unretired.extend(
                approval
                    .items()
                    .iter()
                    .zip(retired)
                    .filter(|(_, outcome)| matches!(outcome, BulkDeletionRetirement::Left(_)))
                    .map(|(item, _)| item.request().review_id),
            );
            report
        })
    }

    /// Refuses the whole set before anything is reserved. Stops checking when
    /// cancelled; `run` then reports every recording untouched.
    async fn admit(
        &self,
        approval: &BulkDeletionReview,
        confirmation: BulkDeletionConfirmation,
        at_ms: i64,
        cancel: &BulkDeletionCancellation,
    ) -> Result<(), BulkExecutionRefusal> {
        use BulkExecutionRefusal::*;
        if !confirmation.confirmed {
            return Err(NotConfirmed);
        }
        if !approval.fully_reviewed() {
            return Err(NotFullyReviewed);
        }
        let same = |(shown, item): (&BulkDeletionRequest, &BulkDeletionItem)| {
            let reviewed = item.request();
            shown.review_id == reviewed.review_id
                && shown.operation_id == reviewed.operation_id
                && shown.selected.id == reviewed.selected.id
                && bulk_deletion::listed(&shown.selected)
                    == bulk_deletion::listed(&reviewed.selected)
        };
        if &confirmation.library != approval.library()
            || confirmation.shown.len() != approval.items().len()
            || !confirmation.shown.iter().zip(approval.items()).all(same)
        {
            return Err(Mismatched);
        }
        self.removal
            .verify_library(approval.library())
            .await
            .map_err(|error| Library(error.to_string()))?;
        for item in approval.items() {
            if cancel.is_cancelled() {
                break;
            }
            let request = item.request();
            let recording_id = request.selected.id.clone();
            match self.operation_used(request.operation_id).await {
                Ok(false) => {}
                Ok(true) => return Err(OperationUsed { recording_id }),
                Err(error) => return Err(Library(error.to_string())),
            }
            self.prove(approval, &recording_id, at_ms, None)
                .await
                .map_err(|reason| Item {
                    recording_id,
                    reason,
                })?;
        }
        Ok(())
    }

    async fn operation_used(&self, operation: Uuid) -> Result<bool, PersistenceError> {
        let store = &self.removal.store;
        let mut unit = store.begin_content_review_write().await?;
        Ok(store
            .content_removal_intent_in(&mut unit, operation)
            .await?
            .is_some()
            || store
                .transcript_deletion_in(&mut unit, operation)
                .await?
                .is_some())
    }

    async fn run(
        &self,
        approval: &BulkDeletionReview,
        at_ms: i64,
        cancel: &BulkDeletionCancellation,
    ) -> BulkDeletionReport {
        let mut report = BulkDeletionReport {
            items: Vec::with_capacity(approval.items().len()),
            cancelled: false,
            unretired: Vec::new(),
        };
        let mut stopped = false;
        for item in approval.items() {
            let recording_id = item.request().selected.id.clone();
            let outcome = if stopped || cancel.is_cancelled() {
                BulkDeletionOutcome::Untouched
            } else {
                let (outcome, errored) = self
                    .delete_one(
                        approval,
                        &recording_id,
                        at_ms,
                        cancel,
                        &mut report.unretired,
                    )
                    .await;
                stopped = errored;
                outcome
            };
            report.items.push(BulkDeletionResult {
                recording_id,
                outcome,
            });
        }
        report.cancelled = cancel.is_cancelled()
            && report
                .items
                .iter()
                .any(|item| matches!(item.outcome, BulkDeletionOutcome::Untouched));
        report
    }

    async fn delete_one(
        &self,
        approval: &BulkDeletionReview,
        recording: &str,
        at_ms: i64,
        cancel: &BulkDeletionCancellation,
        unretired: &mut Vec<Uuid>,
    ) -> (BulkDeletionOutcome, bool) {
        use BulkDeletionOutcome::*;
        let selection = match self
            .carry_approval(approval, recording, Uuid::new_v4(), at_ms)
            .await
        {
            Ok(selection) => selection,
            Err(refusal) => return (Failed(BulkDeletionFailure::Approval(refusal)), true),
        };
        // The approval may have been cancelled, or the set stopped, while
        // the recording was being proved.
        // An error stops the set even if the deletion turns out complete.
        let mut errored = true;
        let outcome = if let Err(refusal) = self.still_approved(approval, recording).await {
            Failed(BulkDeletionFailure::Approval(refusal))
        } else if cancel.is_cancelled() {
            Untouched
        } else {
            match self.removal.delete_content(selection.clone(), at_ms).await {
                Ok(DeleteTranscriptOutcome::Deleted(receipt)) => {
                    errored = false;
                    Completed(receipt)
                }
                Ok(DeleteTranscriptOutcome::Blocked { review }) => {
                    self.settled(&selection, BulkDeletionFailure::Blocked(review.blockers))
                        .await
                }
                Err(error) => {
                    self.settled(&selection, BulkDeletionFailure::Deletion(error.to_string()))
                        .await
                }
            }
        };
        if matches!(outcome, Failed(_) | Untouched) {
            let id = selection.review.key.id;
            let retired = self
                .removal
                .cancel(CancelContentRemovalReviewInput {
                    selection: selection.review,
                    expected_revision: 0,
                    at_ms,
                })
                .await;
            if retired.is_err() {
                unretired.push(id);
            }
        }
        (outcome, errored)
    }

    async fn still_approved(
        &self,
        approval: &BulkDeletionReview,
        recording: &str,
    ) -> Result<(), CarryRefusal> {
        let (item, receipt, _) = approval
            .approved(recording)
            .ok_or(CarryRefusal::NotApproved)?;
        let original = bulk_deletion::selection(item.request(), approval.library());
        if self.removal.receipt(&original).await.ok().as_ref() != Some(receipt) {
            return Err(CarryRefusal::ReceiptChanged);
        }
        Ok(())
    }

    /// What a deletion that reported failure actually left behind.
    async fn settled(
        &self,
        selection: &ContentRemovalIntentSelection,
        failure: BulkDeletionFailure,
    ) -> BulkDeletionOutcome {
        let recording = &selection.review.key.recording_id;
        let store = &self.removal.store;
        let deletion = async {
            let mut unit = store.begin_content_review_write().await?;
            store
                .transcript_deletion_in(&mut unit, selection.operation_id)
                .await
        }
        .await;
        if let Ok(Some(receipt)) = &deletion
            && receipt.completed_at_ms.is_some()
            && receipt.review_id == selection.review.key.id
        {
            return BulkDeletionOutcome::Completed(receipt.clone());
        }
        let live = self
            .removal
            .live_content_deletion(
                recording,
                &selection.review.library,
                ContentInventoryScope::WholeRecording,
            )
            .await;
        let nothing_pending = deletion.is_ok()
            && matches!(&live, Ok(live) if live
                .as_ref()
                .is_none_or(|live| live.operation_id != selection.operation_id));
        if nothing_pending {
            BulkDeletionOutcome::Failed(failure)
        } else {
            BulkDeletionOutcome::NeedsRecovery {
                selection: selection.clone(),
                failure,
            }
        }
    }
}
