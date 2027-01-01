//! Saved rematch passes, read and written for the application's checked save.
use super::*;
use jesinia_application::speakers::{
    RematchHistoryQueries, RematchHistoryStore, SavedRematchOutcome, SavedRematchPass,
};
use sqlx::SqliteConnection;

async fn outcomes(
    db: &mut SqliteConnection,
    pass: &mut SavedRematchPass,
) -> Result<(), PersistenceError> {
    pass.outcomes = sqlx::query_file!("src/speakers/rematch_outcomes.sql", pass.pass_id)
        .fetch_all(db)
        .await
        .map_err(PersistenceError::new)?
        .into_iter()
        .map(|row| {
            Ok(SavedRematchOutcome {
                segment_id: row.segment_id,
                profile_id: row.profile_id,
                result: decode(&row.data)?,
            })
        })
        .collect::<Result<_, PersistenceError>>()?;
    Ok(())
}

async fn pass_record(
    db: &mut SqliteConnection,
    id: &str,
) -> Result<Option<SavedRematchPass>, PersistenceError> {
    let Some(row) = sqlx::query_file!("src/speakers/rematch_pass.sql", id)
        .fetch_optional(&mut *db)
        .await
        .map_err(PersistenceError::new)?
    else {
        return Ok(None);
    };
    let mut pass: SavedRematchPass = decode(&row.data)?;
    outcomes(db, &mut pass).await?;
    Ok(Some(pass))
}

/// Newest first, at most two.
async fn latest_records(
    db: &mut SqliteConnection,
    recording_id: &str,
) -> Result<Vec<SavedRematchPass>, PersistenceError> {
    let rows = sqlx::query_file!("src/speakers/rematch_latest.sql", recording_id)
        .fetch_all(&mut *db)
        .await
        .map_err(PersistenceError::new)?;
    let mut passes = vec![];
    for row in rows {
        let mut pass: SavedRematchPass = decode(&row.data)?;
        outcomes(db, &mut pass).await?;
        passes.push(pass);
    }
    Ok(passes)
}

#[async_trait]
impl RematchHistoryQueries for SqliteStore {
    async fn rematch_pass(&self, id: &str) -> Result<Option<SavedRematchPass>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let pass = pass_record(&mut tx, id).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(pass)
    }
    async fn latest_rematch_passes(
        &self,
        recording_id: &str,
    ) -> Result<Vec<SavedRematchPass>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let passes = latest_records(&mut tx, recording_id).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(passes)
    }
}

#[async_trait]
impl RematchHistoryStore<SqliteEnrollmentUnit> for SqliteStore {
    async fn held_rematch_pass(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        id: &str,
    ) -> Result<Option<SavedRematchPass>, PersistenceError> {
        pass_record(&mut unit.transaction, id).await
    }
    async fn held_latest_rematch_pass(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        recording_id: &str,
    ) -> Result<Option<SavedRematchPass>, PersistenceError> {
        Ok(latest_records(&mut unit.transaction, recording_id)
            .await?
            .into_iter()
            .next())
    }
    async fn held_recording_suggestions(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        recording_id: &str,
    ) -> Result<Vec<SpeakerSuggestion>, PersistenceError> {
        let rows = sqlx::query_file!("src/speakers/suggestions.sql", recording_id)
            .fetch_all(&mut *unit.transaction)
            .await
            .map_err(PersistenceError::new)?;
        let mut suggestions = vec![];
        for row in rows {
            let mut suggestion: SpeakerSuggestion = decode(&row.data)?;
            suggestion.resolutions =
                suggestion_resolutions(&mut unit.transaction, &suggestion.id).await?;
            suggestions.push(suggestion);
        }
        Ok(suggestions)
    }
    async fn held_segment(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        id: &str,
    ) -> Result<Option<TranscriptSegment>, PersistenceError> {
        sqlx::query_file!("src/speakers/segment.sql", id)
            .fetch_optional(&mut *unit.transaction)
            .await
            .map_err(PersistenceError::new)?
            .map(|row| decode(&row.data))
            .transpose()
    }
    async fn insert_rematch_pass(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        pass: &SavedRematchPass,
    ) -> Result<(), PersistenceError> {
        let data = encode(pass)?;
        sqlx::query_file!(
            "src/speakers/rematch_insert_pass.sql",
            pass.pass_id,
            pass.recording_id,
            data
        )
        .execute(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?;
        for (ordinal, outcome) in pass.outcomes.iter().enumerate() {
            let ordinal = i64::try_from(ordinal).map_err(PersistenceError::new)?;
            let data = encode(&outcome.result)?;
            sqlx::query_file!(
                "src/speakers/rematch_insert_outcome.sql",
                pass.pass_id,
                ordinal,
                outcome.segment_id,
                outcome.profile_id,
                data
            )
            .execute(&mut *unit.transaction)
            .await
            .map_err(PersistenceError::new)?;
        }
        Ok(())
    }
}
