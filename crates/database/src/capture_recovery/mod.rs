use super::*;
use async_trait::async_trait;
use parakeet_application::capture::{
    CaptureExclusion, CaptureRecoveryQueries, CaptureRecoveryWrites, CaptureSessionId,
};
use std::{collections::HashMap, io};

#[async_trait]
impl CaptureRecoveryQueries for SqliteStore {
    async fn exclusions(
        &self,
        ids: &[CaptureSessionId],
    ) -> Result<HashMap<CaptureSessionId, CaptureExclusion>, PersistenceError> {
        let mut exclusions = HashMap::new();
        for page in ids.chunks(256) {
            let keys = encode(
                &page
                    .iter()
                    .map(CaptureSessionId::recording_id)
                    .collect::<Vec<_>>(),
            )?;
            let rows = sqlx::query_file!("src/capture_recovery/exclusions.sql", keys)
                .fetch_all(&self.pool)
                .await
                .map_err(PersistenceError::new)?;
            for row in rows {
                let state = match row.state.as_str() {
                    "removed" => CaptureExclusion::Removed,
                    "imported" => CaptureExclusion::Imported,
                    "dismissed" => CaptureExclusion::Dismissed,
                    state => {
                        return Err(PersistenceError::new(io::Error::other(format!(
                            "unexpected capture exclusion {state}"
                        ))));
                    }
                };
                exclusions.insert(page[row.position as usize].clone(), state);
            }
        }
        Ok(exclusions)
    }
}

#[async_trait]
impl CaptureRecoveryWrites for SqliteStore {
    async fn set_dismissed(
        &self,
        id: &CaptureSessionId,
        dismissed: bool,
    ) -> Result<bool, PersistenceError> {
        let id = id.recording_id();
        let result = if dismissed {
            sqlx::query_file!("src/capture_recovery/dismiss.sql", id)
                .execute(&self.pool)
                .await
        } else {
            sqlx::query_file!("src/capture_recovery/restore.sql", id)
                .execute(&self.pool)
                .await
        };
        Ok(result.map_err(PersistenceError::new)?.rows_affected() == 1)
    }
}
