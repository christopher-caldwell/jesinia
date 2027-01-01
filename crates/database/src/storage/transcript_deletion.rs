use super::{content_removal::SqliteAudioRemovalUnit, *};
use jesinia_application::storage::content::inventory::ContentInventoryScope;
use jesinia_application::storage::content::removal_review::{
    LiveTranscriptDeletion, TranscriptDeletionReceipt, TranscriptDeletionStore,
};
use std::collections::BTreeSet;
use uuid::Uuid;

#[async_trait::async_trait]
impl TranscriptDeletionStore for SqliteStore {
    async fn check_transcript_approval(
        &self,
        unit: &mut SqliteAudioRemovalUnit,
        operation: Uuid,
    ) -> Result<bool, PersistenceError> {
        super::automatic_retention::check_grant(unit, &operation.to_string(), true).await
    }

    async fn transcript_deletion_in(
        &self,
        unit: &mut SqliteAudioRemovalUnit,
        operation: Uuid,
    ) -> Result<Option<TranscriptDeletionReceipt>, PersistenceError> {
        read_receipt(&mut unit.transaction, operation).await
    }

    async fn transcript_deletion_receipt(
        &self,
        operation: Uuid,
    ) -> Result<Option<TranscriptDeletionReceipt>, PersistenceError> {
        let mut connection = self.pool.acquire().await.map_err(PersistenceError::new)?;
        read_receipt(&mut connection, operation).await
    }

    async fn start_transcript_deletion(
        &self,
        unit: &mut SqliteAudioRemovalUnit,
        operation: Uuid,
        at_ms: i64,
        library_identity: &str,
    ) -> Result<bool, PersistenceError> {
        let operation = operation.to_string();
        Ok(sqlx::query_file!(
            "src/storage/begin_transcript_deletion.sql",
            operation,
            at_ms,
            library_identity
        )
        .execute(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected()
            == 1)
    }

    async fn settle_transcript_deletion(
        &self,
        unit: &mut SqliteAudioRemovalUnit,
        operation: Uuid,
        cleanup: &BTreeSet<String>,
        at_ms: i64,
    ) -> Result<bool, PersistenceError> {
        // The trigger settles recording data and drops the write fence in this
        // same writer. Until the writer commits, the live fence is visible to peers.
        let operation = operation.to_string();
        let settled = sqlx::query_file!(
            "src/storage/finish_transcript_deletion.sql",
            operation,
            at_ms
        )
        .execute(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected()
            == 1;
        if settled {
            for review in cleanup {
                let deleted =
                    sqlx::query_file!("src/storage/retire_transcript_cleanup_review.sql", review)
                        .execute(&mut *unit.transaction)
                        .await
                        .map_err(PersistenceError::new)?
                        .rows_affected();
                if deleted != 1 {
                    return Err(PersistenceError::new(std::io::Error::other(
                        "reviewed scratch receipt changed",
                    )));
                }
            }
        }
        Ok(settled)
    }

    async fn live_transcript_deletion(
        &self,
        recording: &str,
        scope: ContentInventoryScope,
    ) -> Result<Option<LiveTranscriptDeletion>, PersistenceError> {
        let scope = match scope {
            ContentInventoryScope::TranscriptOnly => "transcript_only",
            ContentInventoryScope::WholeRecording => "whole_recording",
        };
        sqlx::query_file!("src/storage/live_transcript_deletion.sql", recording, scope)
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .map(|row| {
                Ok(LiveTranscriptDeletion {
                    operation_id: Uuid::parse_str(&row.operation_id)
                        .map_err(PersistenceError::new)?,
                    review_id: Uuid::parse_str(&row.review_id).map_err(PersistenceError::new)?,
                    review_revision: row.review_revision,
                    state: row.state,
                    started_at_ms: row.started_at_ms,
                })
            })
            .transpose()
    }
}

async fn read_receipt(
    connection: &mut sqlx::SqliteConnection,
    operation: Uuid,
) -> Result<Option<TranscriptDeletionReceipt>, PersistenceError> {
    let operation = operation.to_string();
    sqlx::query_file!("src/storage/transcript_deletion.sql", operation)
        .fetch_optional(&mut *connection)
        .await
        .map_err(PersistenceError::new)?
        .map(|row| {
            Ok(TranscriptDeletionReceipt {
                operation_id: Uuid::parse_str(&row.operation_id).map_err(PersistenceError::new)?,
                review_id: Uuid::parse_str(&row.review_id).map_err(PersistenceError::new)?,
                recording_id: row.recording_id,
                review_revision: row.review_revision,
                scope: super::content_removal_review::decode_scope(&row.scope)?,
                library_identity: row.library_identity,
                started_at_ms: row.started_at_ms,
                completed_at_ms: row.completed_at_ms,
            })
        })
        .transpose()
}
