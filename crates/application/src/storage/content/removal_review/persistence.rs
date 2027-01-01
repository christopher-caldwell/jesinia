//! Durable review receipts. This service confers no removal authority.
use super::manifest::ReviewProof;
use super::*;
use crate::storage::content::{
    exact_review::{ContentReviewFreshness, ExactContentReviewStore},
    removal::OwnedAudioLibraryBinding,
};
use async_trait::async_trait;
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq)]
pub struct ContentRemovalReviewKey {
    /// Allocate this UUID before sending the request and reuse it on retry.
    pub id: Uuid,
    pub recording_id: String,
    pub scope: ContentInventoryScope,
}

#[derive(Clone)]
pub struct ContentRemovalReviewSelection {
    pub key: ContentRemovalReviewKey,
    pub library: OwnedAudioScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewMarkerProvision {
    ExistingOnly,
    ProvisionStorageMarker,
}

pub struct SaveContentRemovalReviewInput {
    pub selection: ContentRemovalReviewSelection,
    pub markers: ReviewMarkerProvision,
    pub at_ms: i64,
}

pub struct CancelContentRemovalReviewInput {
    pub selection: ContentRemovalReviewSelection,
    pub expected_revision: i64,
    pub at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContentRemovalReviewReceipt {
    pub id: Uuid,
    pub scope: ContentInventoryScope,
    pub revision: i64,
    pub created_at_ms: i64,
    pub cancelled_at_ms: Option<i64>,
    pub summary: ContentRemovalManifestSummary,
}

pub enum SaveContentRemovalReviewOutcome {
    Saved(ContentRemovalReviewReceipt),
    Blocked(Box<ContentRemovalReviewReport>),
}

/// Adapter record includes private scope selectors but never carries payload bytes.
pub struct StoredContentRemovalReview {
    pub selection: ContentRemovalReviewSelection,
    pub receipt: ContentRemovalReviewReceipt,
}

pub enum ContentRemovalReviewCancellation {
    Cancelled(ContentRemovalReviewReceipt),
    Reserved,
    Conflict,
}

#[async_trait]
pub trait ContentRemovalReviewOwnership: crate::recording_work::RecordingWorkOwnership {
    /// Verify the currently selected root and database without provisioning.
    async fn current_library(&self, library: &OwnedAudioScope)
    -> Result<bool, ExactFileGuardError>;

    /// Provision only the required storage marker for an explicit review request.
    async fn provision_storage_marker(
        &self,
        library: &OwnedAudioScope,
    ) -> Result<(), ExactFileGuardError>;
}

#[async_trait]
pub trait ContentRemovalReviewQueries: Send + Sync {
    async fn saved_content_removal_review(
        &self,
        id: Uuid,
    ) -> Result<Option<StoredContentRemovalReview>, PersistenceError>;
}

#[async_trait]
pub trait ContentRemovalReviewStore:
    OwnedAudioLibraryBinding + ContentRemovalReviewQueries + ExactContentReviewStore<Self::Unit>
{
    type Unit: Send;

    async fn begin_content_review_write(&self) -> Result<Self::Unit, PersistenceError>;
    async fn commit_content_review_write(&self, unit: Self::Unit) -> Result<(), PersistenceError>;

    async fn content_removal_review_in(
        &self,
        unit: &mut Self::Unit,
        id: Uuid,
    ) -> Result<Option<StoredContentRemovalReview>, PersistenceError>;

    async fn insert_content_removal_review(
        &self,
        unit: &mut Self::Unit,
        id: Uuid,
        manifest: &ContentReviewManifest,
        summary: &ContentRemovalManifestSummary,
        at_ms: i64,
    ) -> Result<ContentRemovalReviewReceipt, PersistenceError>;

    async fn cancel_content_removal_review(
        &self,
        unit: &mut Self::Unit,
        id: Uuid,
        expected_revision: i64,
        at_ms: i64,
    ) -> Result<ContentRemovalReviewCancellation, PersistenceError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ContentRemovalReviewPersistenceError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error("review not found")]
    NotFound,
    #[error("the review ID belongs to another recording, scope or physical library")]
    RequestConflict,
    #[error("review revision changed")]
    StaleRevision { actual: i64 },
    #[error("a pending removal intent reserves this review")]
    Reserved,
    #[error("the selected physical library changed")]
    ScopeChanged,
    #[error("recording evidence changed before the review could be saved")]
    StaleEvidence,
    #[error("the held review ownership changed")]
    OwnershipChanged,
    #[error("could not provision or verify review ownership")]
    Ownership(#[source] ExactFileGuardError),
    #[error(transparent)]
    Planning(#[from] ReviewContentRemovalError),
    #[error("content review persistence failed")]
    Persistence(#[from] PersistenceError),
    #[error("the durable review worker failed")]
    Worker(#[source] tokio::task::JoinError),
}

/// What one save call did itself. A receipt that another request saved, even
/// under the same ID, leaves this at `Nothing`.
#[derive(Default)]
pub(super) enum SaveTrace {
    #[default]
    Nothing,
    /// This call inserted the receipt, but whether it committed is unknown.
    Committing,
    /// This call inserted and committed the receipt, proving this.
    Inserted(ReviewProof),
}

pub(super) type TraceSink = Arc<std::sync::Mutex<SaveTrace>>;

pub struct ContentRemovalReviewService<S> {
    pub(super) store: Arc<S>,
    pub(super) planner: ContentRemovalReviewPlanner,
    pub(super) ownership: Arc<dyn ContentRemovalReviewOwnership>,
}

impl<S: ContentRemovalReviewStore + 'static> ContentRemovalReviewService<S> {
    pub fn new(
        store: Arc<S>,
        planner: ContentRemovalReviewPlanner,
        ownership: Arc<dyn ContentRemovalReviewOwnership>,
    ) -> Self {
        Self {
            store,
            planner,
            ownership,
        }
    }

    pub async fn save(
        &self,
        input: SaveContentRemovalReviewInput,
    ) -> Result<SaveContentRemovalReviewOutcome, ContentRemovalReviewPersistenceError> {
        self.save_traced(input, TraceSink::default()).await
    }

    /// Also reports whether this call is the one that saved the review.
    pub(super) async fn save_traced(
        &self,
        input: SaveContentRemovalReviewInput,
        trace: TraceSink,
    ) -> Result<SaveContentRemovalReviewOutcome, ContentRemovalReviewPersistenceError> {
        validate_selection(&input.selection)?;
        validate_time(input.at_ms)?;
        let worker = Self::new(
            self.store.clone(),
            self.planner.clone(),
            self.ownership.clone(),
        );
        tokio::spawn(async move { worker.save_inner(input, trace).await })
            .await
            .map_err(ContentRemovalReviewPersistenceError::Worker)?
    }

    async fn save_inner(
        &self,
        input: SaveContentRemovalReviewInput,
        trace: TraceSink,
    ) -> Result<SaveContentRemovalReviewOutcome, ContentRemovalReviewPersistenceError> {
        use SaveContentRemovalReviewOutcome::*;
        self.verify_library(&input.selection.library).await?;
        if let Some(saved) = self
            .store
            .saved_content_removal_review(input.selection.key.id)
            .await?
        {
            return Ok(Saved(match_request(saved, &input.selection)?));
        }

        let mut attempted = self.plan_and_save(&input, &trace).await?;
        if input.markers == ReviewMarkerProvision::ProvisionStorageMarker
            && matches!(&attempted, Blocked(report) if report.blockers == [ContentRemovalReviewBlocker::OwnershipUncertain])
        {
            self.ownership
                .provision_storage_marker(&input.selection.library)
                .await
                .map_err(map_ownership)?;
            attempted = self.plan_and_save(&input, &trace).await?;
        }
        // Another request can commit while this one is discovering a busy guard.
        if matches!(attempted, Blocked(_))
            && let Some(saved) = self
                .store
                .saved_content_removal_review(input.selection.key.id)
                .await?
        {
            self.verify_library(&input.selection.library).await?;
            return Ok(Saved(match_request(saved, &input.selection)?));
        }
        Ok(attempted)
    }

    async fn plan_and_save(
        &self,
        input: &SaveContentRemovalReviewInput,
        trace: &TraceSink,
    ) -> Result<SaveContentRemovalReviewOutcome, ContentRemovalReviewPersistenceError> {
        use SaveContentRemovalReviewOutcome::*;
        let selection = input.selection.clone();
        let planning = ReviewContentRemovalInput {
            recording_id: selection.key.recording_id.clone(),
            scope: selection.key.scope,
            library: selection.library.clone(),
        };
        let worker = Self::new(
            self.store.clone(),
            self.planner.clone(),
            self.ownership.clone(),
        );
        let at_ms = input.at_ms;
        let trace = trace.clone();
        let outcome = self
            .planner
            .with_review(planning, move |held| {
                Box::pin(async move { worker.save_held(held, &selection, at_ms, &trace).await })
            })
            .await
            .map_err(|error| match error {
                ReviewContentRemovalError::NotFound => {
                    ContentRemovalReviewPersistenceError::NotFound
                }
                ReviewContentRemovalError::ScopeChanged => {
                    ContentRemovalReviewPersistenceError::ScopeChanged
                }
                other => other.into(),
            })?;
        match outcome {
            ContentRemovalReviewOutcome::Blocked(report) => Ok(Blocked(Box::new(report))),
            ContentRemovalReviewOutcome::Reviewed { continuation, .. } => Ok(Saved(continuation?)),
        }
    }

    pub(super) async fn save_held(
        &self,
        held: GuardedContentRemovalReview<'_>,
        selection: &ContentRemovalReviewSelection,
        at_ms: i64,
        trace: &TraceSink,
    ) -> Result<ContentRemovalReviewReceipt, ContentRemovalReviewPersistenceError> {
        use ContentRemovalReviewPersistenceError::*;
        let manifest = held.manifest();
        if manifest.library() != &selection.library
            || manifest.database_stamp().recording_id() != selection.key.recording_id
            || manifest.database_stamp().scope() != selection.key.scope
        {
            return Err(ScopeChanged);
        }
        let mut unit = self.store.begin_content_review_write().await?;
        self.verify_library(&selection.library).await?;
        verify_held(&held).await?;
        if let Some(saved) = self
            .store
            .content_removal_review_in(&mut unit, selection.key.id)
            .await?
        {
            return match_request(saved, selection);
        }
        match self
            .store
            .revalidate_content_review(&mut unit, manifest.database_stamp())
            .await?
        {
            ContentReviewFreshness::Unchanged(review)
                if review.stamp == *manifest.database_stamp() => {}
            _ => return Err(StaleEvidence),
        }
        let receipt = self
            .store
            .insert_content_removal_review(
                &mut unit,
                selection.key.id,
                manifest,
                held.summary(),
                at_ms,
            )
            .await?;
        verify_held(&held).await?;
        let proof = held.manifest().proof();
        record(trace, SaveTrace::Committing);
        self.store.commit_content_review_write(unit).await?;
        record(trace, SaveTrace::Inserted(proof));
        Ok(receipt)
    }

    /// Historical receipt read. Scope is verified without reopening content or files.
    pub async fn receipt(
        &self,
        selection: &ContentRemovalReviewSelection,
    ) -> Result<ContentRemovalReviewReceipt, ContentRemovalReviewPersistenceError> {
        validate_selection(selection)?;
        self.verify_library(&selection.library).await?;
        let saved = self
            .store
            .saved_content_removal_review(selection.key.id)
            .await?
            .ok_or(ContentRemovalReviewPersistenceError::NotFound)?;
        match_request(saved, selection)
    }

    /// Cancellation changes receipt state only. It remains available for stale evidence.
    pub async fn cancel(
        &self,
        input: CancelContentRemovalReviewInput,
    ) -> Result<ContentRemovalReviewReceipt, ContentRemovalReviewPersistenceError> {
        use ContentRemovalReviewPersistenceError::*;
        validate_selection(&input.selection)?;
        validate_time(input.at_ms)?;
        if input.expected_revision < 0 {
            return Err(ValidationError("invalid review revision".into()).into());
        }
        let mut unit = self.store.begin_content_review_write().await?;
        self.verify_library(&input.selection.library).await?;
        let saved = self
            .store
            .content_removal_review_in(&mut unit, input.selection.key.id)
            .await?
            .ok_or(NotFound)?;
        let receipt = match_request(saved, &input.selection)?;
        if receipt.cancelled_at_ms.is_some() && input.expected_revision <= receipt.revision {
            return Ok(receipt);
        }
        if receipt.revision != input.expected_revision {
            return Err(StaleRevision {
                actual: receipt.revision,
            });
        }
        if input.at_ms < receipt.created_at_ms {
            return Err(ValidationError("cancellation predates the review".into()).into());
        }
        let updated = match self
            .store
            .cancel_content_removal_review(
                &mut unit,
                receipt.id,
                input.expected_revision,
                input.at_ms,
            )
            .await?
        {
            ContentRemovalReviewCancellation::Cancelled(receipt) => receipt,
            ContentRemovalReviewCancellation::Reserved => return Err(Reserved),
            ContentRemovalReviewCancellation::Conflict => {
                return Err(PersistenceError::new(std::io::Error::other(
                    "review cancellation changed inside the checked writer",
                ))
                .into());
            }
        };
        self.verify_library(&input.selection.library).await?;
        self.store.commit_content_review_write(unit).await?;
        Ok(updated)
    }

    pub(super) async fn verify_library(
        &self,
        library: &OwnedAudioScope,
    ) -> Result<(), ContentRemovalReviewPersistenceError> {
        if !self.store.matches_audio_removal_library(library).await?
            || !self
                .ownership
                .current_library(library)
                .await
                .map_err(map_ownership)?
        {
            return Err(ContentRemovalReviewPersistenceError::ScopeChanged);
        }
        Ok(())
    }
}

fn record(trace: &TraceSink, step: SaveTrace) {
    if let Ok(mut trace) = trace.lock() {
        *trace = step;
    }
}

pub(super) fn validate_selection(
    selection: &ContentRemovalReviewSelection,
) -> Result<(), ValidationError> {
    validate_recording_id(&selection.key.recording_id)?;
    if selection.key.id.is_nil() {
        return Err(ValidationError("review ID must be a non-nil UUID".into()));
    }
    Ok(())
}

pub(super) fn validate_time(at_ms: i64) -> Result<(), ValidationError> {
    if at_ms < 0 {
        return Err(ValidationError("review time must be nonnegative".into()));
    }
    Ok(())
}

pub(super) fn match_request(
    saved: StoredContentRemovalReview,
    selection: &ContentRemovalReviewSelection,
) -> Result<ContentRemovalReviewReceipt, ContentRemovalReviewPersistenceError> {
    if saved.selection.key != selection.key || saved.selection.library != selection.library {
        return Err(ContentRemovalReviewPersistenceError::RequestConflict);
    }
    Ok(saved.receipt)
}

pub(super) async fn verify_held(
    held: &GuardedContentRemovalReview<'_>,
) -> Result<(), ContentRemovalReviewPersistenceError> {
    if !matches!(held.scope_is_held().await, Ok(true)) {
        return Err(ContentRemovalReviewPersistenceError::OwnershipChanged);
    }
    Ok(())
}

fn map_ownership(error: ExactFileGuardError) -> ContentRemovalReviewPersistenceError {
    match error {
        ExactFileGuardError::ScopeChanged => ContentRemovalReviewPersistenceError::ScopeChanged,
        error => ContentRemovalReviewPersistenceError::Ownership(error),
    }
}
