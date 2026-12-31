//! One fixed review over several whole recordings, built only from the reviewed
//! single-recording flow. Reviews are inert receipts: nothing here confirms,
//! prepares, resumes or erases.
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
    /// No receipt was ever saved under this ID.
    NothingSaved,
    /// The receipt is still there, for example because another request has
    /// since reserved it.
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
    removal: ContentRemovalReviewService<S>,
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
            let state = if cancel.load(Ordering::SeqCst) {
                BulkDeletionState::Blocked(BulkDeletionBlocker::NotReviewed)
            } else {
                match self.review_one(&request, &library, at_ms).await {
                    Ok(receipt) => BulkDeletionState::Ready(receipt),
                    Err(blocker) => BulkDeletionState::Blocked(blocker),
                }
            };
            items.push(BulkDeletionItem { request, state });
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

    /// Cancels every receipt this review may have saved. Safe to repeat.
    pub async fn cancel(
        &self,
        review: &BulkDeletionReview,
        at_ms: i64,
    ) -> Vec<BulkDeletionRetirement> {
        let mut outcomes = Vec::with_capacity(review.items.len());
        for item in &review.items {
            outcomes.push(self.retire(&item.request, &review.library, at_ms).await);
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
    ) -> Result<ContentRemovalReviewReceipt, BulkDeletionBlocker> {
        use BulkDeletionBlocker::*;
        let id = &request.selected.id;
        self.unchanged(&request.selected).await?;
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
        let receipt = match self
            .removal
            .save(SaveContentRemovalReviewInput {
                selection: selection(request, library),
                markers: ReviewMarkerProvision::ProvisionStorageMarker,
                at_ms,
            })
            .await
        {
            Ok(SaveContentRemovalReviewOutcome::Saved(receipt)) => receipt,
            Ok(SaveContentRemovalReviewOutcome::Blocked(report)) => {
                return Err(Review(report.blockers));
            }
            Err(error) => {
                // The receipt may have committed before the failure.
                self.retire(request, library, at_ms).await;
                return Err(failed(error));
            }
        };
        if receipt.cancelled_at_ms.is_some() {
            return Err(ReviewCancelled);
        }
        if let Err(blocker) = self.unchanged(&request.selected).await {
            self.retire(request, library, at_ms).await;
            return Err(blocker);
        }
        Ok(receipt)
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

fn failed(error: impl std::fmt::Display) -> BulkDeletionBlocker {
    BulkDeletionBlocker::Failed(error.to_string())
}

fn selection(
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
