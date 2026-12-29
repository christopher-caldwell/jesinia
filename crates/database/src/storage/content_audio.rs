use super::*;
use parakeet_application::storage::content::{
    audio::*,
    evidence::{ContentFactsRevision, MAX_CONTENT_FACTS_PAGE},
};

pub(super) async fn revision(
    db: &mut sqlx::SqliteConnection,
) -> Result<ContentFactsRevision, PersistenceError> {
    let row = sqlx::query_file!("src/storage/content_audio_revision.sql")
        .fetch_one(db)
        .await
        .map_err(PersistenceError::new)?;
    Ok(ContentFactsRevision {
        policy: u64::try_from(row.revision).map_err(PersistenceError::new)?,
        evidence: u64::try_from(row.evidence_revision).map_err(PersistenceError::new)?,
    })
}

#[async_trait::async_trait]
impl ContentAudioQueries for SqliteStore {
    async fn content_audio_inventory(
        &self,
        recording_ids: &[String],
        expected: ContentFactsRevision,
    ) -> Result<ReadContentAudioInventory, PersistenceError> {
        // The scoped targets are read at the page generation. Each later
        // reference batch checks that same generation in its own read snapshot.
        if recording_ids.len() > MAX_CONTENT_FACTS_PAGE as usize {
            return Err(PersistenceError::new(std::io::Error::other(
                "audio recording page exceeds bound",
            )));
        }
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let actual = revision(&mut tx).await?;
        if actual != expected {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(ReadContentAudioInventory::Stale(actual));
        }
        let mut targets = Vec::new();
        let mut truncated_recordings = Vec::new();
        for id in recording_ids {
            let (mut locators, truncated) = read_locators(&mut tx, id).await?;
            if truncated {
                truncated_recordings.push(id.clone());
            }
            targets.append(&mut locators);
        }
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(ReadContentAudioInventory::Observed(ContentAudioInventory {
            targets,
            truncated_recordings,
        }))
    }

    async fn content_audio_references(
        &self,
        after: Option<&str>,
        expected: ContentFactsRevision,
    ) -> Result<ReadContentAudioReferences, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let actual = revision(&mut tx).await?;
        if actual != expected {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(ReadContentAudioReferences::Stale(actual));
        }
        let path_cap = MAX_AUDIO_LOCATOR_BYTES as i64;
        let limit = (AUDIO_REFERENCE_BATCH_SIZE + 1) as i64;
        let start = after.unwrap_or_default();
        let mut rows = sqlx::query_file!(
            "src/storage/content_audio_references.sql",
            path_cap,
            start,
            after,
            limit
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
        tx.commit().await.map_err(PersistenceError::new)?;
        let next = if rows.len() > AUDIO_REFERENCE_BATCH_SIZE {
            rows.pop();
            rows.last().map(|row| row.track_id.clone())
        } else {
            None
        };
        Ok(ReadContentAudioReferences::Observed(
            ContentAudioReferenceBatch {
                references: rows
                    .into_iter()
                    .map(|row| ContentAudioReference {
                        recording_id: row.recording_id,
                        track_id: row.track_id,
                        path: row.path,
                    })
                    .collect(),
                next,
            },
        ))
    }

    async fn current_content_audio_revision(
        &self,
    ) -> Result<ContentFactsRevision, PersistenceError> {
        revision(&mut *self.pool.acquire().await.map_err(PersistenceError::new)?).await
    }
}

pub(super) async fn read_locators(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
) -> Result<(Vec<ContentAudioLocator>, bool), PersistenceError> {
    let path_cap = MAX_AUDIO_LOCATOR_BYTES as i64;
    let target_cap = (MAX_AUDIO_TRACKS_PER_RECORDING + 1) as i64;
    let rows = sqlx::query_file_scalar!(
        "src/storage/content_audio_locators.sql",
        id,
        path_cap,
        target_cap
    )
    .fetch_all(connection)
    .await
    .map_err(PersistenceError::new)?;
    let truncated = rows.len() > MAX_AUDIO_TRACKS_PER_RECORDING;
    let locators = rows
        .iter()
        .take(MAX_AUDIO_TRACKS_PER_RECORDING)
        .map(|row| decode(row))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((locators, truncated))
}
