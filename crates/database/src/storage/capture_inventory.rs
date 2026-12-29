use super::*;
use parakeet_application::{
    capture::CaptureSessionId,
    storage::content::capture_inventory::{CaptureInventoryAnchor, CaptureInventoryQueries},
};

#[async_trait::async_trait]
impl CaptureInventoryQueries for SqliteStore {
    async fn capture_inventory_anchor(
        &self,
        recording_id: &str,
    ) -> Result<Option<CaptureInventoryAnchor>, PersistenceError> {
        let mut connection = self.pool.acquire().await.map_err(PersistenceError::new)?;
        read_capture_anchor(&mut connection, recording_id).await
    }
}

pub(super) async fn read_capture_anchor(
    connection: &mut sqlx::SqliteConnection,
    recording_id: &str,
) -> Result<Option<CaptureInventoryAnchor>, PersistenceError> {
    let row = sqlx::query_file!("src/storage/capture_inventory_anchor.sql", recording_id)
        .fetch_optional(connection)
        .await
        .map_err(PersistenceError::new)?;
    Ok(row.map(|row| {
        let native_hint = row
            .source_key
            .as_deref()
            .and_then(|key| key.strip_prefix("parakeet:capture:"));
        let native = native_hint.and_then(|hint| CaptureSessionId::parse(hint).ok());
        let conflicting = native_hint.is_some()
            && native.as_ref().is_none_or(|id| {
                id.recording_id() != recording_id
                    || (row.has_folder && row.saved_folder.is_none())
                    || (row.has_claim && row.claimed_session.as_deref() != Some(id.as_str()))
            });
        CaptureInventoryAnchor {
            native,
            external: row.external,
            conflicting,
            saved_folder: row.saved_folder,
        }
    }))
}
