use super::*;
use jesinia_application::storage::content::inventory::*;

#[async_trait::async_trait]
impl ContentInventoryQueries for SqliteStore {
    async fn recording_content_inventory(
        &self,
        id: &str,
        depth: ContentInventoryDepth,
    ) -> Result<Option<ContentInventorySnapshot>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let inventory = read_inventory(&mut tx, id, depth).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(inventory)
    }
}

pub(super) async fn read_inventory(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
    depth: ContentInventoryDepth,
) -> Result<Option<ContentInventorySnapshot>, PersistenceError> {
    let Some(recording) =
        sqlx::query_file_scalar!("src/storage/content_inventory_recording.sql", id)
            .fetch_optional(&mut *connection)
            .await
            .map_err(PersistenceError::new)?
    else {
        return Ok(None);
    };
    let observed_revision = super::content_audio::revision(connection).await?;
    let count_lookahead = depth.count_lookahead();
    // SQLite LIMIT -1 selects the full streaming input of each scoped
    // aggregate. No raw rows are transferred to the caller.
    let limit = count_lookahead.map_or(-1, |cap| cap as i64);

    // These reuse the same indexed enrollment evidence as retention
    // preview, in this transaction and without invoking its text sizing.
    let shared = sqlx::query_file!("src/storage/content_preview_dependencies.sql", id)
        .fetch_one(&mut *connection)
        .await
        .map_err(PersistenceError::new)?;
    let unresolved_enrollment =
        sqlx::query_file_scalar!("src/storage/content_preview_enrollment.sql")
            .fetch_one(&mut *connection)
            .await
            .map_err(PersistenceError::new)?;
    let protection = sqlx::query_file!("src/storage/content_protection.sql", id)
        .fetch_one(&mut *connection)
        .await
        .map_err(PersistenceError::new)?;

    let transcript =
        sqlx::query_file_scalar!("src/storage/content_inventory_transcript.sql", id, limit)
            .fetch_one(&mut *connection)
            .await
            .map_err(PersistenceError::new)?;
    let runs = sqlx::query_file_scalar!("src/storage/content_inventory_runs.sql", id, limit)
        .fetch_one(&mut *connection)
        .await
        .map_err(PersistenceError::new)?;
    let derived = sqlx::query_file_scalar!("src/storage/content_inventory_derived.sql", id, limit)
        .fetch_one(&mut *connection)
        .await
        .map_err(PersistenceError::new)?;
    let mut derived: DerivedCopies = decode(&derived)?;
    derived.cleanup_versions = cleanup_count(connection, id, limit).await?;
    let tracks = sqlx::query_file_scalar!("src/storage/content_inventory_tracks.sql", id, limit)
        .fetch_one(&mut *connection)
        .await
        .map_err(PersistenceError::new)?;
    let audio_journals =
        sqlx::query_file_scalar!("src/storage/content_inventory_journals.sql", id, limit)
            .fetch_one(&mut *connection)
            .await
            .map_err(PersistenceError::new)?;
    Ok(Some(ContentInventorySnapshot {
        recording_id: id.into(),
        observed_revision,
        count_lookahead,
        protected: protection.keep_indefinitely,
        linked_enrollment: shared.enrollment,
        unresolved_enrollment,
        recording: decode(&recording)?,
        transcript: decode(&transcript)?,
        runs: decode(&runs)?,
        derived,
        tracks: decode(&tracks)?,
        audio_journals: decode(&audio_journals)?,
    }))
}

// Pre-0033 reviews have no cleanup copies. A missing table on a migrated
// library is a storage error, not evidence that the recording has no copies.
pub(super) async fn cleanup_count(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
    limit: i64,
) -> Result<u64, PersistenceError> {
    use sqlx::migrate::Migrate;
    if !sqlx::query_file_scalar!("src/storage/cleanup_table.sql")
        .fetch_one(&mut *connection)
        .await
        .map_err(PersistenceError::new)?
        && connection
            .list_applied_migrations()
            .await
            .map_err(PersistenceError::new)?
            .last()
            .is_some_and(|m| m.version < 33)
    {
        return Ok(0);
    }
    let count = sqlx::query_file_scalar!("src/storage/cleanup_count.sql", id, limit)
        .fetch_one(&mut *connection)
        .await
        .map_err(PersistenceError::new)?;
    u64::try_from(count).map_err(PersistenceError::new)
}
