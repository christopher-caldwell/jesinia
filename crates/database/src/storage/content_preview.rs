use super::*;
use jesinia_application::{
    jobs::OWNERSHIP_PROTOCOL,
    storage::content::{
        evidence::{ContentFactsRevision, MAX_CONTENT_FACTS_PAGE},
        preview::*,
    },
};

#[async_trait::async_trait]
impl ContentPreviewQueries for SqliteStore {
    async fn content_dependencies(
        &self,
        subjects: &[ContentDependencySubject],
        expected: ContentFactsRevision,
    ) -> Result<ReadContentDependencies, PersistenceError> {
        if subjects.len() > MAX_CONTENT_FACTS_PAGE as usize {
            return Err(PersistenceError::new(std::io::Error::other(
                "content dependency page exceeds its bound",
            )));
        }
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let actual = super::content_audio::revision(&mut tx).await?;
        if actual != expected {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(ReadContentDependencies::Stale(actual));
        }
        let uncertain_enrollment =
            sqlx::query_file_scalar!("src/storage/content_preview_enrollment.sql")
                .fetch_one(&mut *tx)
                .await
                .map_err(PersistenceError::new)?;
        let mut dependencies = Vec::with_capacity(subjects.len());
        for subject in subjects {
            dependencies.push(observe_dependencies(&mut tx, subject, uncertain_enrollment).await?);
        }
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(ReadContentDependencies::Observed(dependencies))
    }
}

async fn observe_dependencies(
    db: &mut sqlx::SqliteConnection,
    subject: &ContentDependencySubject,
    uncertain_enrollment: bool,
) -> Result<ContentDependencies, PersistenceError> {
    let id = &subject.recording_id;
    let row = sqlx::query_file!("src/storage/content_preview_dependencies.sql", id)
        .fetch_one(&mut *db)
        .await
        .map_err(PersistenceError::new)?;
    let run_limit = (MAX_PREVIEW_PROCESSING_RUNS + 1) as i64;
    let runs = sqlx::query_file!("src/storage/content_preview_runs.sql", id, run_limit)
        .fetch_all(&mut *db)
        .await
        .map_err(PersistenceError::new)?;
    let incomplete_processing = runs.len() > MAX_PREVIEW_PROCESSING_RUNS
        || runs
            .iter()
            .any(|run| run.marked && run.protocol.as_deref() != Some(OWNERSHIP_PROTOCOL));
    let processing_run_ids = runs
        .into_iter()
        .take(MAX_PREVIEW_PROCESSING_RUNS)
        .filter(|run| run.protocol.as_deref() == Some(OWNERSHIP_PROTOCOL))
        .map(|run| run.id)
        .collect();
    let transcript = if subject.inspect_transcript {
        let limit = (MAX_PREVIEW_TRANSCRIPT_SEGMENTS + 1) as i64;
        let result = sqlx::query_file!("src/storage/content_preview_transcript.sql", id, limit)
            .fetch_one(&mut *db)
            .await
            .map_err(PersistenceError::new)?;
        let complete =
            result.observed_segments < limit && result.text_segments == result.observed_segments;
        Some(ScopedTranscriptBytes {
            observed_segments: u64::try_from(result.observed_segments)
                .map_err(PersistenceError::new)?,
            logical_bytes: complete
                .then(|| u64::try_from(result.logical_bytes))
                .transpose()
                .map_err(PersistenceError::new)?,
        })
    } else {
        None
    };
    Ok(ContentDependencies {
        recording_id: id.clone(),
        enrollment: row.enrollment,
        uncertain_enrollment,
        saved_corrections: row.saved_corrections,
        saved_notes: row.saved_notes,
        saved_cleanup: super::content_inventory::cleanup_count(db, id, 1).await? > 0,
        dictation_receipt: row.dictation_receipt,
        unfinished_assistance: row.unfinished_assistance,
        processing_run_ids,
        incomplete_processing,
        transcript,
    })
}

impl SqliteStore {
    /// Entry-point continuation integrity. The key never enters a preview response.
    pub async fn content_preview_cursor_key(&self) -> Result<[u8; 32], PersistenceError> {
        sqlx::query_file_scalar!("src/storage/content_preview_cursor_key.sql")
            .fetch_one(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .try_into()
            .map_err(|_| {
                PersistenceError::new(std::io::Error::other("invalid preview cursor key length"))
            })
    }
}
