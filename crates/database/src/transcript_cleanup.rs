//! SQLite adapter for versioned AI transcript cleanup and its explicit consent.
use super::*;
use async_trait::async_trait;
use jesinia_application::transcripts::{
    TranscriptCleanupConsent, TranscriptCleanupQueries, TranscriptCleanupRecording,
    TranscriptCleanupWrites, build_cleanup_source,
};
use jesinia_domain::transcript_cleanup::CleanupVersion;
use sqlx::SqliteConnection;

async fn read_consent(
    db: &mut SqliteConnection,
) -> Result<TranscriptCleanupConsent, PersistenceError> {
    sqlx::query_file_scalar!("src/transcript_cleanup/consent.sql")
        .fetch_optional(db)
        .await
        .map_err(PersistenceError::new)?
        .map(|data| decode(&data))
        .transpose()
        .map(Option::unwrap_or_default)
}

async fn load_recording(
    db: &mut SqliteConnection,
    id: &str,
) -> Result<Option<TranscriptCleanupRecording>, PersistenceError> {
    let Some(detail) = crate::library::retained_detail(db, id).await? else {
        return Ok(None);
    };
    let Some(selection) = crate::library::selection(db, id).await? else {
        return Ok(None);
    };
    let profiles = crate::speakers::profile_records(db).await?;
    Ok(Some(TranscriptCleanupRecording {
        detail,
        profiles,
        correction_sequence: selection.correction_sequence,
    }))
}

#[async_trait]
impl TranscriptCleanupQueries for SqliteStore {
    async fn cleanup_recording(
        &self,
        recording_id: &str,
    ) -> Result<Option<TranscriptCleanupRecording>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let recording = load_recording(&mut *tx, recording_id).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(recording)
    }

    async fn cleanup_consent(&self) -> Result<TranscriptCleanupConsent, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        read_consent(&mut db).await
    }

    async fn cleanup_versions(
        &self,
        recording_id: &str,
    ) -> Result<Vec<CleanupVersion>, PersistenceError> {
        sqlx::query_file_scalar!("src/transcript_cleanup/versions.sql", recording_id)
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .iter()
            .map(|data| decode(data))
            .collect()
    }

    async fn cleanup_version(
        &self,
        recording_id: &str,
        version_id: &str,
    ) -> Result<Option<CleanupVersion>, PersistenceError> {
        sqlx::query_file_scalar!(
            "src/transcript_cleanup/version.sql",
            recording_id,
            version_id
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(PersistenceError::new)?
        .map(|data| decode(&data))
        .transpose()
    }
}

#[async_trait]
impl TranscriptCleanupWrites for SqliteStore {
    async fn append_cleanup_version(
        &self,
        version: &CleanupVersion,
    ) -> Result<bool, PersistenceError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        // Consent, current transcript source and insertion share one write lock.
        let consent = read_consent(&mut *tx).await?;
        if !consent.authorized || consent.route.as_ref() != Some(&version.route) {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(false);
        }
        let Some(recording) = load_recording(&mut *tx, &version.recording_id).await? else {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(false);
        };
        let source = build_cleanup_source(&recording);
        if source.revision != version.base_revision
            || source.correction_sequence != version.base_correction_sequence
            || source.fingerprint != version.base_fingerprint
        {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(false);
        }
        let data = encode(version)?;
        let affected = sqlx::query_file!(
            "src/transcript_cleanup/append_version.sql",
            version.id,
            version.recording_id,
            data
        )
        .execute(&mut *tx)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected();
        if affected != 1 {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(false);
        }
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(true)
    }

    async fn save_cleanup_consent(
        &self,
        consent: &TranscriptCleanupConsent,
    ) -> Result<bool, PersistenceError> {
        let revision = i64::try_from(consent.revision).map_err(PersistenceError::new)?;
        let mut saved = consent.clone();
        saved.revision = consent.revision + 1;
        let data = encode(&saved)?;
        Ok(
            sqlx::query_file!("src/transcript_cleanup/save_consent.sql", revision, data)
                .execute(&self.pool)
                .await
                .map_err(PersistenceError::new)?
                .rows_affected()
                == 1,
        )
    }
}
