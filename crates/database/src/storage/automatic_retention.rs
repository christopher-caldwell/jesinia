use super::{content_removal::SqliteAudioRemovalUnit, *};
use parakeet_application::storage::content::{
    automatic::{AutomaticRetentionApproval, AutomaticRetentionJob, AutomaticRetentionStore},
    evidence::ContentFactsRevision,
};
use parakeet_domain::storage::content::ContentKind;
use uuid::Uuid;

#[async_trait::async_trait]
impl AutomaticRetentionStore for SqliteStore {
    async fn enabled_retention_token(&self) -> Result<Option<String>, PersistenceError> {
        sqlx::query_file_scalar!("src/storage/automatic_retention_enabled.sql")
            .fetch_one(&self.pool)
            .await
            .map_err(PersistenceError::new)
    }

    async fn set_retention_token(
        &self,
        token: Option<&str>,
        preview: Option<ContentFactsRevision>,
    ) -> Result<bool, PersistenceError> {
        let policy = preview
            .map(|preview| revision(preview.policy))
            .transpose()?;
        let evidence = preview
            .map(|preview| revision(preview.evidence))
            .transpose()?;
        Ok(sqlx::query_file!(
            "src/storage/set_automatic_retention.sql",
            token,
            policy,
            evidence
        )
        .execute(&self.pool)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected()
            == 1)
    }

    async fn automatic_job(
        &self,
        recording: &str,
        kind: ContentKind,
    ) -> Result<Option<AutomaticRetentionJob>, PersistenceError> {
        let kind = kind_name(kind);
        sqlx::query_file!("src/storage/automatic_retention_job.sql", recording, kind)
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .map(|row| {
                Ok(AutomaticRetentionJob {
                    operation_id: row.operation_id,
                    review_id: row
                        .review_id
                        .map(|id| Uuid::parse_str(&id))
                        .transpose()
                        .map_err(PersistenceError::new)?,
                })
            })
            .transpose()
    }

    async fn register_automatic_job(
        &self,
        approval: &AutomaticRetentionApproval,
    ) -> Result<bool, PersistenceError> {
        let review = approval.review_id.map(|id| id.to_string());
        let kind = kind_name(approval.kind);
        let policy = revision(approval.revision.policy)?;
        let evidence = revision(approval.revision.evidence)?;
        Ok(sqlx::query_file!(
            "src/storage/register_automatic_retention_job.sql",
            approval.operation_id,
            review,
            approval.recording_id,
            kind,
            approval.enabled_token,
            policy,
            evidence,
            approval.due_at_ms
        )
        .execute(&self.pool)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected()
            == 1)
    }

    async fn refresh_automatic_job(
        &self,
        operation: &str,
        token: &str,
        actual: ContentFactsRevision,
        due_at_ms: i64,
    ) -> Result<bool, PersistenceError> {
        let evidence = revision(actual.evidence)?;
        let policy = revision(actual.policy)?;
        Ok(sqlx::query_file!(
            "src/storage/refresh_automatic_retention_job.sql",
            operation,
            token,
            evidence,
            due_at_ms,
            policy
        )
        .execute(&self.pool)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected()
            == 1)
    }

    async fn finish_automatic_job(&self, operation: &str) -> Result<(), PersistenceError> {
        sqlx::query_file!("src/storage/finish_automatic_retention_job.sql", operation)
            .execute(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        Ok(())
    }
}

pub(super) async fn check_grant(
    unit: &mut SqliteAudioRemovalUnit,
    operation: &str,
    require_evidence: bool,
) -> Result<bool, PersistenceError> {
    sqlx::query_file_scalar!(
        "src/storage/check_automatic_retention_grant.sql",
        operation,
        require_evidence
    )
    .fetch_one(&mut *unit.transaction)
    .await
    .map_err(PersistenceError::new)
}

fn revision(value: u64) -> Result<i64, PersistenceError> {
    i64::try_from(value).map_err(PersistenceError::new)
}

fn kind_name(kind: ContentKind) -> &'static str {
    match kind {
        ContentKind::Audio => "audio",
        ContentKind::Transcript => "transcript",
    }
}
