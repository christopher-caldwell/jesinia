//! Establish durable execution ownership before any staging.
use super::{
    authorization::{check_receipt, match_intent, validate_intent},
    persistence::{validate_time, verify_held},
    *,
};
use crate::recording_work::{RecordingWorkAccess, RecordingWorkLease};
use async_trait::async_trait;
use uuid::Uuid;

pub struct PrepareContentRemovalInput {
    pub selection: ContentRemovalIntentSelection,
    pub at_ms: i64,
}

pub struct AbortContentRemovalExecutionInput {
    pub receipt: ContentRemovalExecutionReceipt,
    pub library: OwnedAudioScope,
    pub at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ContentRemovalExecutionReceipt {
    pub authorization: ContentRemovalAuthorizationReceipt,
    pub prepared_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ContentRemovalExecutionStatus {
    pub prepared_at_ms: i64,
    pub aborted_at_ms: Option<i64>,
}

#[derive(Serialize)]
pub struct PreparedContentRemovalPage {
    pub executions: Vec<ContentRemovalExecutionReceipt>,
    pub next: Option<Uuid>,
}

pub enum PrepareContentRemovalOutcome {
    Prepared(ContentRemovalExecutionReceipt),
    Blocked(Box<ContentRemovalReviewReport>),
}

#[async_trait]
pub trait ContentRemovalExecutionStore: ContentRemovalIntentStore {
    async fn prepare_content_removal_execution(
        &self,
        unit: &mut Self::Unit,
        operation: Uuid,
        at_ms: i64,
    ) -> Result<Option<ContentRemovalIntentStatus>, PersistenceError>;

    async fn abort_content_removal_execution(
        &self,
        unit: &mut Self::Unit,
        operation: Uuid,
        at_ms: i64,
    ) -> Result<Option<ContentRemovalIntentStatus>, PersistenceError>;

    async fn prepared_content_removal_executions(
        &self,
        library: &OwnedAudioScope,
        after: Option<Uuid>,
    ) -> Result<PreparedContentRemovalPage, PersistenceError>;
}

impl<S: ContentRemovalExecutionStore + 'static> ContentRemovalReviewService<S> {
    pub async fn prepare_execution(
        &self,
        input: PrepareContentRemovalInput,
    ) -> Result<PrepareContentRemovalOutcome, ContentRemovalIntentError> {
        validate_intent(&input.selection)?;
        validate_time(input.at_ms)?;
        let worker = Self::new(
            self.store.clone(),
            self.planner.clone(),
            self.ownership.clone(),
        );
        tokio::spawn(async move { worker.prepare_execution_inner(input).await })
            .await
            .map_err(ContentRemovalIntentError::Worker)?
    }

    async fn prepare_execution_inner(
        &self,
        input: PrepareContentRemovalInput,
    ) -> Result<PrepareContentRemovalOutcome, ContentRemovalIntentError> {
        use PrepareContentRemovalOutcome::*;
        let authorization = self.intent_status(&input.selection).await?;
        if let Some(receipt) = pending_or_prepared(&authorization)? {
            return Ok(Prepared(receipt));
        }
        if input.at_ms < authorization.receipt.authorized_at_ms {
            return Err(ValidationError("execution start predates authorization".into()).into());
        }
        let recording_id = &input.selection.review.key.recording_id;
        let Some(lease) = self
            .ownership
            .try_acquire(recording_id, RecordingWorkAccess::Exclusive)
            .await
            .map_err(ContentRemovalIntentError::RecordingWorkOwnership)?
        else {
            let status = self.intent_status(&input.selection).await?;
            return pending_or_prepared(&status)?
                .map(Prepared)
                .ok_or(ContentRemovalIntentError::RecordingWorkBusy);
        };
        let reviewed = self.receipt(&input.selection.review).await?;
        check_receipt(&reviewed, &input.selection, input.at_ms)?;
        let worker = Self::new(
            self.store.clone(),
            self.planner.clone(),
            self.ownership.clone(),
        );
        let retry = input.selection.clone();
        let proof = self
            .with_fresh_intent_proof(retry.clone(), reviewed, move |held, reviewed| {
                Box::pin(async move {
                    worker
                        .prepare_held(held, input, authorization.receipt, reviewed, lease.as_ref())
                        .await
                })
            })
            .await?;
        match proof {
            ContentRemovalReviewOutcome::Reviewed { continuation, .. } => {
                Ok(Prepared(continuation?))
            }
            ContentRemovalReviewOutcome::Blocked(report) => {
                let status = self.intent_status(&retry).await?;
                if let Some(receipt) = pending_or_prepared(&status)? {
                    return Ok(Prepared(receipt));
                }
                Ok(Blocked(Box::new(report)))
            }
        }
    }

    async fn prepare_held(
        &self,
        mut held: GuardedContentRemovalReview<'_>,
        input: PrepareContentRemovalInput,
        authorization: ContentRemovalAuthorizationReceipt,
        reviewed: ContentRemovalReviewReceipt,
        lease: &dyn RecordingWorkLease,
    ) -> Result<ContentRemovalExecutionReceipt, ContentRemovalIntentError> {
        let selected = &input.selection;
        let operation = selected.operation_id;
        let mut unit = self.begin_held_intent_write(&held, selected).await?;
        lease
            .verify()
            .await
            .map_err(ContentRemovalIntentError::RecordingWorkOwnership)?;
        let intent = self
            .store
            .content_removal_intent_in(&mut unit, operation)
            .await?
            .ok_or(ContentRemovalIntentError::IntentNotFound)?;
        let status = match_intent(intent, selected)?;
        if status.receipt != authorization {
            return Err(ContentRemovalIntentError::OperationConflict);
        }
        if let Some(receipt) = pending_or_prepared(&status)? {
            return Ok(receipt);
        }
        self.recheck_held_intent_review(&mut unit, &held, selected, reviewed, input.at_ms)
            .await?;
        if !held.alias_snapshot_unchanged().await? {
            return Err(ContentRemovalReviewPersistenceError::StaleEvidence.into());
        }
        let prepared = self
            .store
            .prepare_content_removal_execution(&mut unit, operation, input.at_ms)
            .await?
            .ok_or(ContentRemovalIntentError::OperationConflict)?;
        let receipt =
            prepared_receipt(&prepared).ok_or(ContentRemovalIntentError::OperationConflict)?;
        verify_held(&held).await?;
        lease
            .verify()
            .await
            .map_err(ContentRemovalIntentError::RecordingWorkOwnership)?;
        self.store.commit_content_review_write(unit).await?;
        Ok(receipt)
    }

    pub async fn prepared_executions(
        &self,
        library: &OwnedAudioScope,
        after: Option<Uuid>,
    ) -> Result<PreparedContentRemovalPage, ContentRemovalIntentError> {
        self.verify_library(library).await?;
        Ok(self
            .store
            .prepared_content_removal_executions(library, after)
            .await?)
    }

    pub async fn abort_prepared_execution(
        &self,
        input: AbortContentRemovalExecutionInput,
    ) -> Result<ContentRemovalIntentStatus, ContentRemovalIntentError> {
        validate_time(input.at_ms)?;
        let operation = input.receipt.authorization.operation_id;
        let mut unit = self.store.begin_content_review_write().await?;
        self.verify_library(&input.library).await?;
        let intent = self
            .store
            .content_removal_intent_in(&mut unit, operation)
            .await?
            .ok_or(ContentRemovalIntentError::IntentNotFound)?;
        if intent.review.library != input.library
            || prepared_receipt(&intent.status).as_ref() != Some(&input.receipt)
        {
            return Err(ContentRemovalIntentError::OperationConflict);
        }
        if intent.status.phase() == ContentRemovalIntentPhase::Aborted {
            return Ok(intent.status);
        }
        if input.at_ms < input.receipt.prepared_at_ms {
            return Err(ValidationError("execution abort predates preparation".into()).into());
        }
        let aborted = self
            .store
            .abort_content_removal_execution(&mut unit, operation, input.at_ms)
            .await?
            .ok_or(ContentRemovalIntentError::OperationConflict)?;
        self.verify_library(&input.library).await?;
        self.store.commit_content_review_write(unit).await?;
        Ok(aborted)
    }
}

fn pending_or_prepared(
    status: &ContentRemovalIntentStatus,
) -> Result<Option<ContentRemovalExecutionReceipt>, ContentRemovalIntentError> {
    match status.phase() {
        ContentRemovalIntentPhase::Pending => Ok(None),
        ContentRemovalIntentPhase::Prepared => Ok(prepared_receipt(status)),
        actual => Err(ContentRemovalIntentError::IntentPhase { actual }),
    }
}

fn prepared_receipt(status: &ContentRemovalIntentStatus) -> Option<ContentRemovalExecutionReceipt> {
    status
        .execution
        .as_ref()
        .map(|execution| ContentRemovalExecutionReceipt {
            authorization: status.receipt.clone(),
            prepared_at_ms: execution.prepared_at_ms,
        })
}
