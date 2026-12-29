//! Explicit confirmation reserves a review. Transfer and execution use a later boundary.
use super::{
    persistence::{match_request, validate_selection, validate_time, verify_held},
    *,
};
use crate::storage::content::exact_review::ContentReviewFreshness;
use async_trait::async_trait;
use std::{future::Future, pin::Pin};
use uuid::Uuid;

pub const CONTENT_REMOVAL_INTENT_PAGE_SIZE: usize = 64;

#[derive(Clone)]
pub struct ContentRemovalIntentSelection {
    pub operation_id: Uuid,
    pub review: ContentRemovalReviewSelection,
    pub expected_revision: i64,
}

pub struct ConfirmContentRemovalInput {
    pub selection: ContentRemovalIntentSelection,
    pub at_ms: i64,
}

pub struct WithdrawContentRemovalInput {
    pub receipt: ContentRemovalAuthorizationReceipt,
    pub library: OwnedAudioScope,
    pub at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ContentRemovalAuthorizationReceipt {
    pub operation_id: Uuid,
    pub review_id: Uuid,
    pub scope: ContentInventoryScope,
    pub review_revision: i64,
    pub authorized_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ContentRemovalIntentStatus {
    pub receipt: ContentRemovalAuthorizationReceipt,
    pub withdrawn_at_ms: Option<i64>,
    pub execution: Option<ContentRemovalExecutionStatus>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentRemovalIntentPhase {
    Pending,
    Withdrawn,
    Prepared,
    Aborted,
}

impl ContentRemovalIntentStatus {
    pub fn phase(&self) -> ContentRemovalIntentPhase {
        match &self.execution {
            Some(execution) if execution.aborted_at_ms.is_some() => {
                ContentRemovalIntentPhase::Aborted
            }
            Some(_) => ContentRemovalIntentPhase::Prepared,
            None if self.withdrawn_at_ms.is_some() => ContentRemovalIntentPhase::Withdrawn,
            None => ContentRemovalIntentPhase::Pending,
        }
    }
}

pub struct StoredContentRemovalIntent {
    pub review: ContentRemovalReviewSelection,
    pub status: ContentRemovalIntentStatus,
}

pub struct SavedContentReviewEvidence {
    pub format_version: i64,
    pub payload: Vec<u8>,
    pub digest: [u8; 32],
}

#[derive(Serialize)]
pub struct PendingContentRemovalPage {
    pub intents: Vec<ContentRemovalAuthorizationReceipt>,
    pub next: Option<Uuid>,
}

pub enum ConfirmContentRemovalOutcome {
    Authorized(ContentRemovalAuthorizationReceipt),
    Blocked(Box<ContentRemovalReviewReport>),
}

#[async_trait]
pub trait ContentRemovalIntentStore: ContentRemovalReviewStore {
    async fn saved_content_review_evidence(
        &self,
        review: Uuid,
    ) -> Result<Option<SavedContentReviewEvidence>, PersistenceError>;

    async fn saved_content_removal_intent(
        &self,
        operation: Uuid,
    ) -> Result<Option<StoredContentRemovalIntent>, PersistenceError>;

    async fn pending_content_removal_intents(
        &self,
        library: &OwnedAudioScope,
        after: Option<Uuid>,
    ) -> Result<PendingContentRemovalPage, PersistenceError>;

    async fn content_removal_intent_in(
        &self,
        unit: &mut Self::Unit,
        operation: Uuid,
    ) -> Result<Option<StoredContentRemovalIntent>, PersistenceError>;

    /// Compare the exact stored bytes within the held writer. Payload hashing
    /// and manifest reconstruction must have already finished.
    async fn content_manifest_matches_in(
        &self,
        unit: &mut Self::Unit,
        review: Uuid,
        manifest: &ContentReviewManifest,
    ) -> Result<bool, PersistenceError>;

    async fn reserve_content_removal_intent(
        &self,
        unit: &mut Self::Unit,
        input: &ConfirmContentRemovalInput,
    ) -> Result<Option<ContentRemovalAuthorizationReceipt>, PersistenceError>;

    async fn withdraw_content_removal_intent(
        &self,
        unit: &mut Self::Unit,
        operation: Uuid,
        at_ms: i64,
    ) -> Result<Option<ContentRemovalIntentStatus>, PersistenceError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ContentRemovalIntentError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Review(#[from] ContentRemovalReviewPersistenceError),
    #[error(transparent)]
    Planning(#[from] ReviewContentRemovalError),
    #[error("content removal intent persistence failed")]
    Persistence(#[from] PersistenceError),
    #[error("the content removal intent worker failed")]
    Worker(#[source] tokio::task::JoinError),
    #[error("the saved review was cancelled")]
    CancelledReview,
    #[error("the selected review revision changed")]
    StaleReview { actual: i64 },
    #[error("the saved versioned review evidence is missing")]
    MissingEvidence,
    #[error("the fresh proof differs from the saved review evidence")]
    ChangedProof,
    #[error("the recording already has a pending removal intent")]
    CompetingIntent,
    #[error("the operation ID belongs to another confirmation")]
    OperationConflict,
    #[error("the content removal intent was not found")]
    IntentNotFound,
    #[error("the content removal intent is in a different phase")]
    IntentPhase { actual: ContentRemovalIntentPhase },
    #[error("recording work is active")]
    RecordingWorkBusy,
    #[error("could not establish recording work ownership")]
    RecordingWorkOwnership(#[source] crate::recording_work::RecordingWorkError),
}

impl<S: ContentRemovalIntentStore + 'static> ContentRemovalReviewService<S> {
    pub async fn confirm(
        &self,
        input: ConfirmContentRemovalInput,
    ) -> Result<ConfirmContentRemovalOutcome, ContentRemovalIntentError> {
        validate_intent(&input.selection)?;
        validate_time(input.at_ms)?;
        let worker = Self::new(
            self.store.clone(),
            self.planner.clone(),
            self.ownership.clone(),
        );
        tokio::spawn(async move { worker.confirm_inner(input).await })
            .await
            .map_err(ContentRemovalIntentError::Worker)?
    }

    async fn confirm_inner(
        &self,
        input: ConfirmContentRemovalInput,
    ) -> Result<ConfirmContentRemovalOutcome, ContentRemovalIntentError> {
        use ConfirmContentRemovalOutcome::*;
        let selected = &input.selection;
        self.verify_library(&selected.review.library).await?;
        if let Some(intent) = self
            .store
            .saved_content_removal_intent(selected.operation_id)
            .await?
        {
            return Ok(Authorized(match_intent(intent, selected)?.receipt));
        }
        let receipt = self.receipt(&selected.review).await?;
        check_receipt(&receipt, selected, input.at_ms)?;
        let retry = selected.clone();
        let worker = Self::new(
            self.store.clone(),
            self.planner.clone(),
            self.ownership.clone(),
        );
        let outcome = self
            .with_fresh_intent_proof(retry.clone(), receipt, move |held, reviewed| {
                Box::pin(async move { worker.reserve_held(held, &input, reviewed).await })
            })
            .await?;
        match outcome {
            ContentRemovalReviewOutcome::Reviewed { continuation, .. } => {
                Ok(Authorized(continuation?))
            }
            ContentRemovalReviewOutcome::Blocked(report) => {
                // A peer can commit while this attempt observes its busy guard.
                if let Some(intent) = self
                    .store
                    .saved_content_removal_intent(retry.operation_id)
                    .await?
                {
                    self.verify_library(&retry.review.library).await?;
                    return Ok(Authorized(match_intent(intent, &retry)?.receipt));
                }
                Ok(Blocked(Box::new(report)))
            }
        }
    }

    pub(super) async fn with_fresh_intent_proof<T, F>(
        &self,
        selection: ContentRemovalIntentSelection,
        reviewed: ContentRemovalReviewReceipt,
        next: F,
    ) -> Result<
        ContentRemovalReviewOutcome<Result<T, ContentRemovalIntentError>>,
        ContentRemovalIntentError,
    >
    where
        T: Send + 'static,
        F: for<'a> FnOnce(
                GuardedContentRemovalReview<'a>,
                ContentRemovalReviewReceipt,
            ) -> Pin<
                Box<dyn Future<Output = Result<T, ContentRemovalIntentError>> + Send + 'a>,
            > + Send
            + 'static,
    {
        let evidence = self
            .store
            .saved_content_review_evidence(reviewed.id)
            .await?
            .ok_or(ContentRemovalIntentError::MissingEvidence)?;
        if evidence.format_version != ContentReviewManifest::FORMAT_VERSION {
            return Err(ContentRemovalIntentError::ChangedProof);
        }
        let planning = ReviewContentRemovalInput {
            recording_id: selection.review.key.recording_id,
            scope: selection.review.key.scope,
            library: selection.review.library,
        };
        Ok(self
            .planner
            .with_review(planning, move |held| {
                Box::pin(async move {
                    let manifest = held.manifest();
                    if evidence.payload != manifest.payload()
                        || &evidence.digest != manifest.digest()
                        || &reviewed.summary != held.summary()
                    {
                        return Err(ContentRemovalIntentError::ChangedProof);
                    }
                    drop(evidence);
                    next(held, reviewed).await
                })
            })
            .await?)
    }

    pub(super) async fn begin_held_intent_write(
        &self,
        held: &GuardedContentRemovalReview<'_>,
        selected: &ContentRemovalIntentSelection,
    ) -> Result<S::Unit, ContentRemovalIntentError> {
        let manifest = held.manifest();
        if manifest.library() != &selected.review.library
            || manifest.database_stamp().recording_id() != selected.review.key.recording_id
            || manifest.database_stamp().scope() != selected.review.key.scope
        {
            return Err(ContentRemovalReviewPersistenceError::ScopeChanged.into());
        }
        let unit = self.store.begin_content_review_write().await?;
        self.verify_library(&selected.review.library).await?;
        verify_held(held).await?;
        Ok(unit)
    }

    pub(super) async fn recheck_held_intent_review(
        &self,
        unit: &mut S::Unit,
        held: &GuardedContentRemovalReview<'_>,
        selected: &ContentRemovalIntentSelection,
        reviewed: ContentRemovalReviewReceipt,
        at_ms: i64,
    ) -> Result<(), ContentRemovalIntentError> {
        use ContentRemovalIntentError::*;
        let manifest = held.manifest();
        let saved = self
            .store
            .content_removal_review_in(unit, reviewed.id)
            .await?
            .ok_or(MissingEvidence)?;
        let receipt = match_request(saved, &selected.review)?;
        check_receipt(&receipt, selected, at_ms)?;
        if receipt != reviewed
            || !self
                .store
                .content_manifest_matches_in(unit, receipt.id, manifest)
                .await?
        {
            return Err(ChangedProof);
        }
        match self
            .store
            .revalidate_content_review(unit, manifest.database_stamp())
            .await?
        {
            ContentReviewFreshness::Unchanged(review)
                if review.stamp == *manifest.database_stamp() =>
            {
                Ok(())
            }
            _ => Err(Review(ContentRemovalReviewPersistenceError::StaleEvidence)),
        }
    }

    async fn reserve_held(
        &self,
        held: GuardedContentRemovalReview<'_>,
        input: &ConfirmContentRemovalInput,
        reviewed: ContentRemovalReviewReceipt,
    ) -> Result<ContentRemovalAuthorizationReceipt, ContentRemovalIntentError> {
        let selected = &input.selection;
        let mut unit = self.begin_held_intent_write(&held, selected).await?;
        if let Some(intent) = self
            .store
            .content_removal_intent_in(&mut unit, selected.operation_id)
            .await?
        {
            return Ok(match_intent(intent, selected)?.receipt);
        }
        self.recheck_held_intent_review(&mut unit, &held, selected, reviewed, input.at_ms)
            .await?;
        let authorized = self
            .store
            .reserve_content_removal_intent(&mut unit, input)
            .await?
            .ok_or(ContentRemovalIntentError::CompetingIntent)?;
        verify_held(&held).await?;
        self.store.commit_content_review_write(unit).await?;
        Ok(authorized)
    }

    pub async fn pending_intents(
        &self,
        library: &OwnedAudioScope,
        after: Option<Uuid>,
    ) -> Result<PendingContentRemovalPage, ContentRemovalIntentError> {
        self.verify_library(library).await?;
        Ok(self
            .store
            .pending_content_removal_intents(library, after)
            .await?)
    }

    pub async fn intent_status(
        &self,
        selected: &ContentRemovalIntentSelection,
    ) -> Result<ContentRemovalIntentStatus, ContentRemovalIntentError> {
        validate_intent(selected)?;
        self.verify_library(&selected.review.library).await?;
        let intent = self
            .store
            .saved_content_removal_intent(selected.operation_id)
            .await?
            .ok_or(ContentRemovalIntentError::IntentNotFound)?;
        match_intent(intent, selected)
    }

    pub async fn withdraw(
        &self,
        input: WithdrawContentRemovalInput,
    ) -> Result<ContentRemovalIntentStatus, ContentRemovalIntentError> {
        validate_time(input.at_ms)?;
        let operation = input.receipt.operation_id;
        let mut unit = self.store.begin_content_review_write().await?;
        self.verify_library(&input.library).await?;
        let intent = self
            .store
            .content_removal_intent_in(&mut unit, operation)
            .await?
            .ok_or(ContentRemovalIntentError::IntentNotFound)?;
        if intent.review.library != input.library || intent.status.receipt != input.receipt {
            return Err(ContentRemovalIntentError::OperationConflict);
        }
        let status = intent.status;
        match status.phase() {
            ContentRemovalIntentPhase::Withdrawn => return Ok(status),
            ContentRemovalIntentPhase::Pending => {}
            actual => return Err(ContentRemovalIntentError::IntentPhase { actual }),
        }
        if input.at_ms < status.receipt.authorized_at_ms {
            return Err(ValidationError("withdrawal predates authorization".into()).into());
        }
        let withdrawn = self
            .store
            .withdraw_content_removal_intent(&mut unit, operation, input.at_ms)
            .await?
            .ok_or(ContentRemovalIntentError::OperationConflict)?;
        self.verify_library(&input.library).await?;
        self.store.commit_content_review_write(unit).await?;
        Ok(withdrawn)
    }
}

pub(super) fn validate_intent(
    selection: &ContentRemovalIntentSelection,
) -> Result<(), ValidationError> {
    validate_selection(&selection.review)?;
    if selection.operation_id.is_nil()
        || selection.operation_id == selection.review.key.id
        || selection.expected_revision < 0
    {
        return Err(ValidationError(
            "a distinct operation UUID and valid review revision are required".into(),
        ));
    }
    Ok(())
}

pub(super) fn check_receipt(
    receipt: &ContentRemovalReviewReceipt,
    selection: &ContentRemovalIntentSelection,
    at_ms: i64,
) -> Result<(), ContentRemovalIntentError> {
    if receipt.cancelled_at_ms.is_some() {
        return Err(ContentRemovalIntentError::CancelledReview);
    }
    if receipt.revision != selection.expected_revision {
        return Err(ContentRemovalIntentError::StaleReview {
            actual: receipt.revision,
        });
    }
    if at_ms < receipt.created_at_ms {
        return Err(ValidationError("confirmation predates the review".into()).into());
    }
    Ok(())
}

pub(super) fn match_intent(
    intent: StoredContentRemovalIntent,
    selected: &ContentRemovalIntentSelection,
) -> Result<ContentRemovalIntentStatus, ContentRemovalIntentError> {
    if intent.review.key != selected.review.key
        || intent.review.library != selected.review.library
        || intent.status.receipt.review_revision != selected.expected_revision
        || intent.status.receipt.operation_id != selected.operation_id
    {
        return Err(ContentRemovalIntentError::OperationConflict);
    }
    Ok(intent.status)
}
