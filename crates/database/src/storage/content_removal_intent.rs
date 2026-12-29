use super::{content_removal::SqliteAudioRemovalUnit, content_removal_review::decode_scope, *};
use parakeet_application::storage::content::{removal::OwnedAudioScope, removal_review::*};
use uuid::Uuid;

struct IntentRow {
    operation_id: String,
    review_id: String,
    recording_id: String,
    review_revision: i64,
    authorized_at_ms: i64,
    withdrawn_at_ms: Option<i64>,
    prepared_at_ms: Option<i64>,
    aborted_at_ms: Option<i64>,
    scope: String,
    library: String,
}

impl IntentRow {
    fn decoded(self) -> Result<StoredContentRemovalIntent, PersistenceError> {
        let operation_id = Uuid::parse_str(&self.operation_id).map_err(PersistenceError::new)?;
        let review_id = Uuid::parse_str(&self.review_id).map_err(PersistenceError::new)?;
        let scope = decode_scope(&self.scope)?;
        Ok(StoredContentRemovalIntent {
            review: ContentRemovalReviewSelection {
                key: ContentRemovalReviewKey {
                    id: review_id,
                    recording_id: self.recording_id,
                    scope,
                },
                library: decode(&self.library)?,
            },
            status: ContentRemovalIntentStatus {
                receipt: ContentRemovalAuthorizationReceipt {
                    operation_id,
                    review_id,
                    scope,
                    review_revision: self.review_revision,
                    authorized_at_ms: self.authorized_at_ms,
                },
                withdrawn_at_ms: self.withdrawn_at_ms,
                execution: self.prepared_at_ms.map(|prepared_at_ms| {
                    ContentRemovalExecutionStatus {
                        prepared_at_ms,
                        aborted_at_ms: self.aborted_at_ms,
                    }
                }),
            },
        })
    }
}

#[async_trait::async_trait]
impl ContentRemovalExecutionStore for SqliteStore {
    async fn prepare_content_removal_execution(
        &self,
        unit: &mut SqliteAudioRemovalUnit,
        operation: Uuid,
        at_ms: i64,
    ) -> Result<Option<ContentRemovalIntentStatus>, PersistenceError> {
        let id = operation.to_string();
        if sqlx::query_file_scalar!(
            "src/storage/prepare_content_removal_execution.sql",
            id,
            at_ms
        )
        .fetch_optional(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?
        .is_none()
        {
            return Ok(None);
        }
        Ok(read(&mut unit.transaction, operation)
            .await?
            .map(|intent| intent.status))
    }

    async fn abort_content_removal_execution(
        &self,
        unit: &mut SqliteAudioRemovalUnit,
        operation: Uuid,
        at_ms: i64,
    ) -> Result<Option<ContentRemovalIntentStatus>, PersistenceError> {
        let id = operation.to_string();
        if sqlx::query_file_scalar!("src/storage/abort_content_removal_execution.sql", id, at_ms)
            .fetch_optional(&mut *unit.transaction)
            .await
            .map_err(PersistenceError::new)?
            .is_none()
        {
            return Ok(None);
        }
        Ok(read(&mut unit.transaction, operation)
            .await?
            .map(|intent| intent.status))
    }

    async fn prepared_content_removal_executions(
        &self,
        library: &OwnedAudioScope,
        after: Option<Uuid>,
    ) -> Result<PreparedContentRemovalPage, PersistenceError> {
        let cursor = after.map(|id| id.to_string()).unwrap_or_default();
        let library = encode(library)?;
        let limit = (CONTENT_REMOVAL_INTENT_PAGE_SIZE + 1) as i64;
        let mut rows = sqlx::query_file_as!(
            IntentRow,
            "src/storage/page_prepared_content_removal_executions.sql",
            cursor,
            library,
            limit,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(PersistenceError::new)?;
        let more = rows.len() > CONTENT_REMOVAL_INTENT_PAGE_SIZE;
        rows.truncate(CONTENT_REMOVAL_INTENT_PAGE_SIZE);
        let executions = rows
            .into_iter()
            .map(|row| {
                let status = row.decoded()?.status;
                let execution = status.execution.ok_or_else(|| {
                    PersistenceError::new(std::io::Error::other(
                        "prepared execution lacks its start receipt",
                    ))
                })?;
                Ok(ContentRemovalExecutionReceipt {
                    authorization: status.receipt,
                    prepared_at_ms: execution.prepared_at_ms,
                })
            })
            .collect::<Result<Vec<_>, PersistenceError>>()?;
        let next = executions
            .last()
            .filter(|_| more)
            .map(|item| item.authorization.operation_id);
        Ok(PreparedContentRemovalPage { executions, next })
    }
}

async fn read(
    db: &mut sqlx::SqliteConnection,
    operation: Uuid,
) -> Result<Option<StoredContentRemovalIntent>, PersistenceError> {
    let operation = operation.to_string();
    sqlx::query_file_as!(
        IntentRow,
        "src/storage/read_content_removal_intent.sql",
        operation
    )
    .fetch_optional(db)
    .await
    .map_err(PersistenceError::new)?
    .map(IntentRow::decoded)
    .transpose()
}

#[async_trait::async_trait]
impl ContentRemovalIntentStore for SqliteStore {
    async fn saved_content_review_evidence(
        &self,
        review: Uuid,
    ) -> Result<Option<SavedContentReviewEvidence>, PersistenceError> {
        let review = review.to_string();
        sqlx::query_file!("src/storage/read_content_review_evidence.sql", review)
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .map(|row| {
                let digest = row.digest.try_into().map_err(|_| {
                    PersistenceError::new(std::io::Error::other(
                        "invalid content review digest length",
                    ))
                })?;
                Ok(SavedContentReviewEvidence {
                    format_version: row.format_version,
                    payload: row.payload,
                    digest,
                })
            })
            .transpose()
    }

    async fn saved_content_removal_intent(
        &self,
        operation: Uuid,
    ) -> Result<Option<StoredContentRemovalIntent>, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        read(&mut db, operation).await
    }

    async fn pending_content_removal_intents(
        &self,
        library: &OwnedAudioScope,
        after: Option<Uuid>,
    ) -> Result<PendingContentRemovalPage, PersistenceError> {
        let cursor = after.map(|id| id.to_string()).unwrap_or_default();
        let library = encode(library)?;
        let limit = (CONTENT_REMOVAL_INTENT_PAGE_SIZE + 1) as i64;
        let mut rows = sqlx::query_file_as!(
            IntentRow,
            "src/storage/page_pending_content_removal_intents.sql",
            cursor,
            library,
            limit
        )
        .fetch_all(&self.pool)
        .await
        .map_err(PersistenceError::new)?;
        let more = rows.len() > CONTENT_REMOVAL_INTENT_PAGE_SIZE;
        rows.truncate(CONTENT_REMOVAL_INTENT_PAGE_SIZE);
        let intents = rows
            .into_iter()
            .map(|row| row.decoded().map(|intent| intent.status.receipt))
            .collect::<Result<Vec<_>, _>>()?;
        let next = intents
            .last()
            .filter(|_| more)
            .map(|receipt| receipt.operation_id);
        Ok(PendingContentRemovalPage { intents, next })
    }

    async fn content_removal_intent_in(
        &self,
        unit: &mut SqliteAudioRemovalUnit,
        operation: Uuid,
    ) -> Result<Option<StoredContentRemovalIntent>, PersistenceError> {
        read(&mut unit.transaction, operation).await
    }

    async fn content_manifest_matches_in(
        &self,
        unit: &mut SqliteAudioRemovalUnit,
        review: Uuid,
        manifest: &ContentReviewManifest,
    ) -> Result<bool, PersistenceError> {
        let review = review.to_string();
        let version = ContentReviewManifest::FORMAT_VERSION;
        let digest = manifest.digest().as_slice();
        let payload = manifest.payload();
        sqlx::query_file_scalar!(
            "src/storage/content_review_manifest_matches.sql",
            review,
            version,
            digest,
            payload
        )
        .fetch_one(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)
    }

    async fn reserve_content_removal_intent(
        &self,
        unit: &mut SqliteAudioRemovalUnit,
        input: &ConfirmContentRemovalInput,
    ) -> Result<Option<ContentRemovalAuthorizationReceipt>, PersistenceError> {
        let selection = &input.selection;
        let operation = selection.operation_id.to_string();
        let review = selection.review.key.id.to_string();
        let revision = selection.expected_revision;
        let at_ms = input.at_ms;
        Ok(sqlx::query_file_scalar!(
            "src/storage/reserve_content_removal_intent.sql",
            operation,
            review,
            revision,
            at_ms
        )
        .fetch_optional(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?
        .map(|_| ContentRemovalAuthorizationReceipt {
            operation_id: selection.operation_id,
            review_id: selection.review.key.id,
            scope: selection.review.key.scope,
            review_revision: revision,
            authorized_at_ms: at_ms,
        }))
    }

    async fn withdraw_content_removal_intent(
        &self,
        unit: &mut SqliteAudioRemovalUnit,
        operation: Uuid,
        at_ms: i64,
    ) -> Result<Option<ContentRemovalIntentStatus>, PersistenceError> {
        let id = operation.to_string();
        if sqlx::query_file_scalar!("src/storage/withdraw_content_removal_intent.sql", id, at_ms)
            .fetch_optional(&mut *unit.transaction)
            .await
            .map_err(PersistenceError::new)?
            .is_none()
        {
            return Ok(None);
        }
        Ok(read(&mut unit.transaction, operation)
            .await?
            .map(|intent| intent.status))
    }
}
