use super::*;
use parakeet_application::storage::content::{
    audio::AUDIO_REFERENCE_BATCH_SIZE, evidence::ContentFactsRevision, processing_inventory::*,
};

#[async_trait::async_trait]
impl ProcessingInventoryQueries for SqliteStore {
    async fn processing_inventory_runs(
        &self,
        recording_id: &str,
        after: Option<&str>,
        expected: ContentFactsRevision,
    ) -> Result<Option<Vec<ProcessingArtifactRun>>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        if content_audio::revision(&mut tx).await? != expected {
            return Ok(None);
        }
        let runs = read_processing_runs(&mut tx, recording_id, after).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(Some(runs))
    }

    async fn count_processing_source_references(
        &self,
        recording_id: &str,
        run_ids: &[String],
        expected: ContentFactsRevision,
    ) -> Result<Option<u64>, PersistenceError> {
        if run_ids.len() > AUDIO_REFERENCE_BATCH_SIZE {
            return Err(PersistenceError::new(std::io::Error::other(
                "processing reference batch exceeds bound",
            )));
        }
        let ids = serde_json::to_string(run_ids).map_err(PersistenceError::new)?;
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        if content_audio::revision(&mut tx).await? != expected {
            return Ok(None);
        }
        let count = sqlx::query_file_scalar!(
            "src/storage/processing_inventory_references.sql",
            recording_id,
            ids
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(Some(u64::try_from(count).map_err(PersistenceError::new)?))
    }
}

pub(super) async fn read_processing_runs(
    connection: &mut sqlx::SqliteConnection,
    recording_id: &str,
    after: Option<&str>,
) -> Result<Vec<ProcessingArtifactRun>, PersistenceError> {
    let limit = PROCESSING_INVENTORY_BATCH as i64;
    let rows = sqlx::query_file!(
        "src/storage/processing_inventory_runs.sql",
        recording_id,
        after,
        limit
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(PersistenceError::new)?;
    Ok(rows
        .into_iter()
        .map(|row| {
            use ProcessingConfigurationEvidence::*;
            let configuration = match (row.has_config, row.has_request, row.bound) {
                (false, _, _) => Absent,
                (_, false, _) => LegacyOrUnbound,
                (_, _, true) if row.model.is_some() && row.track_id.is_some() => BoundRequest,
                _ => Conflicting,
            };
            ProcessingArtifactRun {
                id: row.id,
                active: row.active,
                configuration,
                model: row.model,
                recording_id: recording_id.into(),
                track_id: row.track_id,
                has_result: row.has_result,
                has_raw_result: row.has_raw,
            }
        })
        .collect())
}
