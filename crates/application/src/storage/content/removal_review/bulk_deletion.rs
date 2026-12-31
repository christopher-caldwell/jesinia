//! One fixed review over several whole recordings, built only from the reviewed
//! single-recording flow. Reviews are inert receipts: nothing here confirms,
//! prepares, resumes or erases.
use super::manifest::ReviewProof;
use super::*;
use crate::LibraryQueries;
use jesinia_domain::Recording;
use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

/// One selected recording. Allocate fresh IDs for every review.
#[derive(Clone)]
pub struct BulkDeletionRequest {
    /// The record as it was listed when selected.
    pub selected: Recording,
    pub review_id: Uuid,
    /// Reserved for the later confirmation. Nothing is stored under it here.
    pub operation_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkDeletionBlocker {
    NotFound,
    /// Title, time, duration or source differ from what was selected.
    Changed,
    /// Only native captures can be deleted.
    Unsupported,
    /// Something is using the recording now. A point-in-time check.
    ActiveWork,
    /// An earlier deletion is pending or interrupted. Finish or cancel it on
    /// that recording alone.
    UnfinishedDeletion {
        scope: ContentInventoryScope,
        operation_id: Uuid,
    },
    Review(Vec<ContentRemovalReviewBlocker>),
    /// The review ID names a receipt that was already cancelled.
    ReviewCancelled,
    /// The review ID was already in use, so what it proved is unknown.
    ReviewReused,
    /// The review was cancelled before reaching this recording.
    NotReviewed,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkDeletionState {
    Ready(ContentRemovalReviewReceipt),
    Blocked(BulkDeletionBlocker),
}

pub struct BulkDeletionItem {
    request: BulkDeletionRequest,
    state: BulkDeletionState,
    /// Present exactly when the item is ready.
    proof: Option<ReviewProof>,
    saved: Saved,
}

/// Whether this review is the one that saved the receipt under its review ID.
/// Only then may it cancel it.
#[derive(Clone, Copy)]
enum Saved {
    ByThisReview,
    NotByThisReview,
    Unknown,
}

impl BulkDeletionItem {
    pub fn request(&self) -> &BulkDeletionRequest {
        &self.request
    }
    pub fn state(&self) -> &BulkDeletionState {
        &self.state
    }
}

/// Every requested recording, in request order, with what was found for it.
pub struct BulkDeletionReview {
    library: OwnedAudioScope,
    items: Vec<BulkDeletionItem>,
    cancelled: bool,
}

impl BulkDeletionReview {
    pub fn library(&self) -> &OwnedAudioScope {
        &self.library
    }
    pub fn items(&self) -> &[BulkDeletionItem] {
        &self.items
    }
    pub(super) fn approved(
        &self,
        recording: &str,
    ) -> Option<(
        &BulkDeletionItem,
        &ContentRemovalReviewReceipt,
        &ReviewProof,
    )> {
        let item = self
            .items
            .iter()
            .find(|item| item.request.selected.id == recording)?;
        let BulkDeletionState::Ready(receipt) = &item.state else {
            return None;
        };
        Some((item, receipt, item.proof.as_ref()?))
    }
    pub fn cancelled(&self) -> bool {
        self.cancelled
    }
    /// Only a complete set with nothing blocked may later be confirmed. These
    /// receipts do not all stay current: deleting one recording stales the
    /// others, so each needs a new review right before its own deletion.
    pub fn fully_reviewed(&self) -> bool {
        !self.cancelled
            && self
                .items
                .iter()
                .all(|item| matches!(item.state, BulkDeletionState::Ready(_)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkDeletionRetirement {
    Cancelled,
    /// This review saved no receipt, so whatever is under the ID is left alone.
    NothingSaved,
    /// A receipt is or may be there, for example because another request has
    /// since reserved it or the save could not be confirmed.
    Left(String),
}

#[derive(Debug, thiserror::Error)]
pub enum BulkDeletionError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Library(#[from] ContentRemovalReviewPersistenceError),
}

pub struct BulkDeletionReviewService<S> {
    records: Arc<dyn LibraryQueries>,
    pub(super) removal: ContentRemovalReviewService<S>,
}

impl<S: TranscriptDeletionStore + 'static> BulkDeletionReviewService<S> {
    pub fn new(records: Arc<dyn LibraryQueries>, removal: ContentRemovalReviewService<S>) -> Self {
        Self { records, removal }
    }

    /// Reviews each recording in turn. A blocked or failed one is reported and
    /// the rest continue. Setting `cancel` stops before the next recording and
    /// cancels the receipts already saved. Dropping the future instead leaves
    /// unstarted receipts, which authorize nothing.
    pub async fn review(
        &self,
        requests: Vec<BulkDeletionRequest>,
        library: OwnedAudioScope,
        at_ms: i64,
        cancel: &AtomicBool,
    ) -> Result<BulkDeletionReview, BulkDeletionError> {
        validate(&requests)?;
        validate_time(at_ms)?;
        self.removal.verify_library(&library).await?;
        let mut items = Vec::with_capacity(requests.len());
        for request in requests {
            let trace = TraceSink::default();
            let result = if cancel.load(Ordering::SeqCst) {
                Err(BulkDeletionBlocker::NotReviewed)
            } else {
                self.review_one(&request, &library, at_ms, &trace).await
            };
            let saved = saved(&trace);
            let (state, proof) = match result {
                Ok((receipt, mut proof)) => {
                    // Each proof lists the whole library's references. Keep one
                    // copy while they agree.
                    if let Some(shared) = items
                        .iter()
                        .rev()
                        .find_map(|item: &BulkDeletionItem| item.proof.as_ref())
                        && shared.references == proof.references
                    {
                        proof.references = shared.references.clone();
                    }
                    (BulkDeletionState::Ready(receipt), Some(proof))
                }
                Err(blocker) => (BulkDeletionState::Blocked(blocker), None),
            };
            items.push(BulkDeletionItem {
                request,
                state,
                proof,
                saved,
            });
        }
        let mut review = BulkDeletionReview {
            library,
            items,
            cancelled: false,
        };
        if cancel.load(Ordering::SeqCst) {
            review.cancelled = true;
            self.cancel(&review, at_ms).await;
        }
        Ok(review)
    }

    /// Cancels the receipts this review saved, and no others. Safe to repeat.
    pub async fn cancel(
        &self,
        review: &BulkDeletionReview,
        at_ms: i64,
    ) -> Vec<BulkDeletionRetirement> {
        let mut outcomes = Vec::with_capacity(review.items.len());
        for item in &review.items {
            outcomes.push(match item.saved {
                Saved::ByThisReview => self.retire(&item.request, &review.library, at_ms).await,
                Saved::NotByThisReview => BulkDeletionRetirement::NothingSaved,
                Saved::Unknown => BulkDeletionRetirement::Left(
                    "the save could not be confirmed, so nothing was cancelled".into(),
                ),
            });
        }
        outcomes
    }

    async fn retire(
        &self,
        request: &BulkDeletionRequest,
        library: &OwnedAudioScope,
        at_ms: i64,
    ) -> BulkDeletionRetirement {
        match self
            .removal
            .cancel(CancelContentRemovalReviewInput {
                selection: selection(request, library),
                // Unconfirmed receipts are at their first revision.
                expected_revision: 0,
                at_ms,
            })
            .await
        {
            Ok(_) => BulkDeletionRetirement::Cancelled,
            Err(ContentRemovalReviewPersistenceError::NotFound) => {
                BulkDeletionRetirement::NothingSaved
            }
            Err(error) => BulkDeletionRetirement::Left(error.to_string()),
        }
    }

    async fn review_one(
        &self,
        request: &BulkDeletionRequest,
        library: &OwnedAudioScope,
        at_ms: i64,
        trace: &TraceSink,
    ) -> Result<(ContentRemovalReviewReceipt, ReviewProof), BulkDeletionBlocker> {
        use BulkDeletionBlocker::*;
        self.available(&request.selected, library).await?;
        let receipt = match self
            .removal
            .save_traced(
                SaveContentRemovalReviewInput {
                    selection: selection(request, library),
                    markers: ReviewMarkerProvision::ProvisionStorageMarker,
                    at_ms,
                },
                trace.clone(),
            )
            .await
        {
            Ok(SaveContentRemovalReviewOutcome::Saved(receipt)) => receipt,
            Ok(SaveContentRemovalReviewOutcome::Blocked(report)) => {
                return Err(Review(report.blockers));
            }
            Err(error) => {
                // A failure after the commit still leaves this review's receipt.
                if matches!(saved(trace), Saved::ByThisReview) {
                    self.retire(request, library, at_ms).await;
                }
                return Err(failed(error));
            }
        };
        if receipt.cancelled_at_ms.is_some() {
            return Err(ReviewCancelled);
        }
        let proof = match trace.lock().as_deref() {
            Ok(SaveTrace::Inserted(proof)) => proof.clone(),
            _ => return Err(ReviewReused),
        };
        if let Err(blocker) = self.unchanged(&request.selected).await {
            self.retire(request, library, at_ms).await;
            return Err(blocker);
        }
        Ok((receipt, proof))
    }

    /// The record still matches, nothing is pending on it and it is not in use.
    pub(super) async fn available(
        &self,
        selected: &Recording,
        library: &OwnedAudioScope,
    ) -> Result<(), BulkDeletionBlocker> {
        use BulkDeletionBlocker::*;
        let id = &selected.id;
        self.unchanged(selected).await?;
        for scope in [
            ContentInventoryScope::WholeRecording,
            ContentInventoryScope::TranscriptOnly,
        ] {
            if let Some(live) = self
                .removal
                .live_content_deletion(id, library, scope)
                .await
                .map_err(failed)?
            {
                return Err(UnfinishedDeletion {
                    scope,
                    operation_id: live.operation_id,
                });
            }
        }
        if self.removal.cannot_delete(id).await.map_err(failed)? {
            return Err(Unsupported);
        }
        if self.removal.in_use(id).await.map_err(failed)? {
            return Err(ActiveWork);
        }
        Ok(())
    }

    async fn unchanged(&self, selected: &Recording) -> Result<(), BulkDeletionBlocker> {
        let current = self
            .records
            .detail(&selected.id)
            .await
            .map_err(failed)?
            .ok_or(BulkDeletionBlocker::NotFound)?
            .recording;
        let listed = |r: &Recording| {
            (
                r.source_key.clone(),
                r.source_kind.clone(),
                r.source_title.clone(),
                r.title_override.clone(),
                r.generated_title.clone(),
                r.created_at.clone(),
                r.duration_ms,
            )
        };
        if listed(&current) != listed(selected) {
            return Err(BulkDeletionBlocker::Changed);
        }
        Ok(())
    }
}

fn saved(trace: &TraceSink) -> Saved {
    match trace.lock().as_deref() {
        Ok(SaveTrace::Nothing) => Saved::NotByThisReview,
        Ok(SaveTrace::Inserted(_)) => Saved::ByThisReview,
        Ok(SaveTrace::Committing) | Err(_) => Saved::Unknown,
    }
}

fn failed(error: impl std::fmt::Display) -> BulkDeletionBlocker {
    BulkDeletionBlocker::Failed(error.to_string())
}

pub(super) fn selection(
    request: &BulkDeletionRequest,
    library: &OwnedAudioScope,
) -> ContentRemovalReviewSelection {
    ContentRemovalReviewSelection {
        library: library.clone(),
        key: ContentRemovalReviewKey {
            id: request.review_id,
            recording_id: request.selected.id.clone(),
            scope: ContentInventoryScope::WholeRecording,
        },
    }
}

fn validate(requests: &[BulkDeletionRequest]) -> Result<(), ValidationError> {
    if requests.is_empty() {
        return Err(ValidationError("select at least one recording".into()));
    }
    let mut recordings = HashSet::new();
    let mut ids = HashSet::new();
    for request in requests {
        validate_recording_id(&request.selected.id)?;
        if !recordings.insert(&request.selected.id) {
            return Err(ValidationError("a recording is selected twice".into()));
        }
        for id in [request.review_id, request.operation_id] {
            if id.is_nil() || !ids.insert(id) {
                return Err(ValidationError(
                    "review and operation IDs must be unique non-nil UUIDs".into(),
                ));
            }
        }
    }
    Ok(())
}
