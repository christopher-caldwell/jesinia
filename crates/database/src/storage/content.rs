use super::*;
use parakeet_application::storage::content::*;
use parakeet_domain::storage::content::ContentRetentionPolicy;

#[async_trait::async_trait]
impl ContentRetentionQueries for SqliteStore {
    async fn content_retention_policy(
        &self,
    ) -> Result<ContentRetentionPolicySnapshot, PersistenceError> {
        let row = sqlx::query_file!("src/storage/content_policy.sql")
            .fetch_one(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        Ok(ContentRetentionPolicySnapshot {
            policy: decode(&row.data)?,
            revision: u64::try_from(row.revision).map_err(PersistenceError::new)?,
            policy_updated_at: row.policy_updated_at,
        })
    }

    async fn content_protection(
        &self,
        recording_id: &str,
    ) -> Result<Option<ContentProtectionSnapshot>, PersistenceError> {
        sqlx::query_file!("src/storage/content_protection.sql", recording_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .map(|row| {
                Ok(ContentProtectionSnapshot {
                    recording_id: row.recording_id,
                    keep_indefinitely: row.keep_indefinitely,
                    revision: u64::try_from(row.revision).map_err(PersistenceError::new)?,
                })
            })
            .transpose()
    }
}

#[async_trait::async_trait]
impl ContentRetentionWrites for SqliteStore {
    async fn save_content_retention_policy(
        &self,
        policy: &ContentRetentionPolicy,
        expected_revision: u64,
        expected_evidence_revision: Option<u64>,
        at: &str,
    ) -> Result<Option<ContentRetentionPolicySnapshot>, PersistenceError> {
        let data = encode(policy)?;
        let expected_revision = i64::try_from(expected_revision).map_err(PersistenceError::new)?;
        let snapshot = |revision: i64, data: &str, policy_updated_at| {
            Ok(ContentRetentionPolicySnapshot {
                policy: decode(data)?,
                revision: u64::try_from(revision).map_err(PersistenceError::new)?,
                policy_updated_at,
            })
        };
        if let Some(evidence) = expected_evidence_revision {
            let evidence = i64::try_from(evidence).map_err(PersistenceError::new)?;
            return sqlx::query_file!(
                "src/storage/save_previewed_content_policy.sql",
                data,
                at,
                expected_revision,
                evidence
            )
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .map(|row| snapshot(row.revision, &row.data, row.policy_updated_at))
            .transpose();
        }
        sqlx::query_file!(
            "src/storage/save_content_policy.sql",
            data,
            at,
            expected_revision
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(PersistenceError::new)?
        .map(|row| snapshot(row.revision, &row.data, row.policy_updated_at))
        .transpose()
    }

    async fn set_content_protection(
        &self,
        input: &SetContentProtectionInput,
    ) -> Result<SetContentProtectionOutcome, PersistenceError> {
        let expected_revision =
            i64::try_from(input.expected_revision).map_err(PersistenceError::new)?;
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let revision =
            sqlx::query_file_scalar!("src/storage/bump_content_revision.sql", expected_revision)
                .fetch_optional(&mut *tx)
                .await
                .map_err(PersistenceError::new)?;
        let Some(revision) = revision else {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(SetContentProtectionOutcome::Conflict);
        };
        let row = sqlx::query_file!(
            "src/storage/set_content_protection.sql",
            input.recording_id,
            input.keep_indefinitely
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
        let Some(row) = row else {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(SetContentProtectionOutcome::RecordingNotFound);
        };
        let snapshot = ContentProtectionSnapshot {
            recording_id: row.recording_id,
            keep_indefinitely: row.keep_indefinitely,
            revision: u64::try_from(revision).map_err(PersistenceError::new)?,
        };
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(SetContentProtectionOutcome::Saved(snapshot))
    }
}
