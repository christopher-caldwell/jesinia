use super::*;
use parakeet_application::storage::content::evidence::*;

#[async_trait::async_trait]
impl ContentFactsQueries for SqliteStore {
    async fn content_facts_snapshot(
        &self,
        after_recording_id: Option<&str>,
        limit: u32,
        expected_revision: Option<ContentFactsRevision>,
    ) -> Result<ReadContentFactsSnapshot, PersistenceError> {
        self.read_content_facts(after_recording_id, None, limit, expected_revision)
            .await
    }
}

#[async_trait::async_trait]
impl RecordingContentFactsQueries for SqliteStore {
    async fn recording_content_facts(
        &self,
        recording_id: &str,
        expected_revision: Option<ContentFactsRevision>,
    ) -> Result<ReadContentFactsSnapshot, PersistenceError> {
        self.read_content_facts(None, Some(recording_id), 1, expected_revision)
            .await
    }
}

impl SqliteStore {
    async fn read_content_facts(
        &self,
        after_recording_id: Option<&str>,
        exact_id: Option<&str>,
        limit: u32,
        expected_revision: Option<ContentFactsRevision>,
    ) -> Result<ReadContentFactsSnapshot, PersistenceError> {
        // The first SELECT pins policy, protection and evidence to this WAL
        // snapshot. End the read before applying policy or inspecting files.
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let policy = sqlx::query_file!("src/storage/content_evidence_policy.sql")
            .fetch_one(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
        let revision = ContentFactsRevision {
            policy: u64::try_from(policy.revision).map_err(PersistenceError::new)?,
            evidence: u64::try_from(policy.evidence_revision).map_err(PersistenceError::new)?,
        };
        if let Some(expected) = expected_revision
            && expected != revision
        {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(ReadContentFactsSnapshot::Stale {
                expected,
                actual: revision,
            });
        }
        let saved_policy = decode(&policy.data)?;
        let limit = limit.min(MAX_CONTENT_FACTS_PAGE);
        let fetch_limit = i64::from(limit) + 1;
        let start = exact_id.or(after_recording_id).unwrap_or_default();
        let rows = sqlx::query_file!(
            "src/storage/content_evidence_recordings.sql",
            start,
            after_recording_id,
            fetch_limit,
            exact_id
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
        let has_more = rows.len() > limit as usize;
        let mut recordings = Vec::with_capacity(rows.len().min(limit as usize));
        for row in rows.into_iter().take(limit as usize) {
            recordings
                .push(recording_facts(&mut tx, &row.recording_id, decode(&row.facts)?).await?);
        }
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(ReadContentFactsSnapshot::Observed(ContentFactsSnapshot {
            revision,
            saved_policy,
            recordings,
            has_more,
        }))
    }
}

async fn recording_facts(
    db: &mut sqlx::SqliteConnection,
    id: &str,
    header: RecordingEvidenceHeader,
) -> Result<RecordingEvidence, PersistenceError> {
    let source_limit = (MAX_SOURCE_EVIDENCE + 1) as i64;
    let run_limit = (MAX_RECOVERABLE_RUNS + 1) as i64;
    Ok(RecordingEvidence {
        header,
        sources: sqlx::query_file_scalar!(
            "src/storage/content_evidence_sources.sql",
            id,
            source_limit
        )
        .fetch_all(&mut *db)
        .await
        .map_err(PersistenceError::new)?
        .iter()
        .map(|row| decode(row))
        .collect::<Result<_, _>>()?,
        current: sqlx::query_file_scalar!(
            "src/storage/content_evidence_current.sql",
            id,
            source_limit
        )
        .fetch_all(&mut *db)
        .await
        .map_err(PersistenceError::new)?
        .iter()
        .map(|row| decode(row))
        .collect::<Result<_, _>>()?,
        deliveries: sqlx::query_file_scalar!("src/storage/content_evidence_delivery.sql", id)
            .fetch_all(&mut *db)
            .await
            .map_err(PersistenceError::new)?
            .iter()
            .map(|row| decode(row))
            .collect::<Result<_, _>>()?,
        unsettled: sqlx::query_file_scalar!(
            "src/storage/content_evidence_unsettled.sql",
            id,
            run_limit
        )
        .fetch_all(db)
        .await
        .map_err(PersistenceError::new)?
        .iter()
        .map(|row| decode(row))
        .collect::<Result<_, _>>()?,
    })
}
