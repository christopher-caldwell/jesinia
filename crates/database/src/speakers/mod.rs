use super::*;
use async_trait::async_trait;
use parakeet_application::speakers::{
    SpeakerQueries, SpeakerSuggestion, SpeakerWrites, SuggestionResolution,
};
#[async_trait]
impl SpeakerQueries for SqliteStore {
    async fn suggestion(&self, id: &str) -> Result<Option<SpeakerSuggestion>, PersistenceError> {
        let row = sqlx::query_file!("src/speakers/suggestion.sql", id)
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        if let Some(row) = row {
            let mut suggestion: SpeakerSuggestion = decode(&row.data)?;
            suggestion.resolutions = self.suggestion_resolutions(id).await?;
            Ok(Some(suggestion))
        } else {
            Ok(None)
        }
    }
    async fn suggestions(
        &self,
        recording: Option<&str>,
    ) -> Result<Vec<SpeakerSuggestion>, PersistenceError> {
        let rows = sqlx::query_file!("src/speakers/suggestions.sql", recording)
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        let mut output = vec![];
        for row in rows {
            let mut suggestion: SpeakerSuggestion = decode(&row.data)?;
            suggestion.resolutions = self.suggestion_resolutions(&suggestion.id).await?;
            output.push(suggestion);
        }
        Ok(output)
    }
    async fn profiles(&self) -> Result<Vec<SpeakerProfile>, PersistenceError> {
        Ok(sqlx::query_file!("src/speakers/list.sql")
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .into_iter()
            .map(|r| SpeakerProfile {
                id: r.id,
                name: r.name,
                created_at: r.created_at,
            })
            .collect())
    }
    async fn examples(&self, profile: Option<&str>) -> Result<Vec<VoiceExample>, PersistenceError> {
        sqlx::query_file!("src/speakers/examples.sql", profile)
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .iter()
            .map(|r| decode(&r.data))
            .collect()
    }
    async fn segment(&self, id: &str) -> Result<Option<TranscriptSegment>, PersistenceError> {
        sqlx::query_file!("src/speakers/segment.sql", id)
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .map(|r| decode(&r.data))
            .transpose()
    }
    async fn corrections(&self, id: &str) -> Result<Vec<Correction>, PersistenceError> {
        sqlx::query_file!("src/speakers/history.sql", id)
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .iter()
            .map(|r| {
                let mut c: Correction = decode(&r.data)?;
                c.profile_id = r.profile_id.clone();
                Ok(c)
            })
            .collect()
    }
}
#[async_trait]
impl SpeakerWrites for SqliteStore {
    async fn save_suggestion(&self, s: &SpeakerSuggestion) -> Result<(), PersistenceError> {
        let data = encode(s)?;
        sqlx::query_file!(
            "src/speakers/save_suggestion.sql",
            s.id,
            s.recording_id,
            data
        )
        .execute(&self.pool)
        .await
        .map_err(PersistenceError::new)?;
        Ok(())
    }
    async fn resolve_suggestion(
        &self,
        r: &SuggestionResolution,
        expected_revision: usize,
        correction: Option<&Correction>,
        expected_correction_revision: usize,
    ) -> Result<bool, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let data = encode(r)?;
        let expected_revision = expected_revision as i64;
        let result = sqlx::query_file!(
            "src/speakers/resolve_suggestion.sql",
            r.id,
            r.suggestion_id,
            r.profile_id,
            data,
            expected_revision
        )
        .execute(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
        if result.rows_affected() != 1 {
            return Ok(false);
        }
        if let Some(c) = correction {
            let data = encode(c)?;
            let expected = expected_correction_revision as i64;
            let result = sqlx::query_file!(
                "src/speakers/correct.sql",
                c.id,
                c.segment_id,
                c.profile_id,
                data,
                expected
            )
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
            if result.rows_affected() != 1 {
                return Ok(false);
            }
        }
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(true)
    }
    async fn create_profile(&self, p: &SpeakerProfile) -> Result<(), PersistenceError> {
        sqlx::query_file!("src/speakers/create.sql", p.id, p.name, p.created_at)
            .execute(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        Ok(())
    }
    async fn rename_profile(&self, id: &str, name: &str) -> Result<bool, PersistenceError> {
        Ok(sqlx::query_file!("src/speakers/rename.sql", id, name)
            .execute(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .rows_affected()
            > 0)
    }
    async fn delete_profile(&self, id: &str) -> Result<bool, PersistenceError> {
        Ok(sqlx::query_file!("src/speakers/delete.sql", id)
            .execute(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .rows_affected()
            > 0)
    }
    async fn enroll(&self, e: &VoiceExample) -> Result<(), PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        insert_example(&mut db, e).await
    }
    async fn remove_example(&self, id: &str) -> Result<bool, PersistenceError> {
        Ok(sqlx::query_file!("src/speakers/remove_example.sql", id)
            .execute(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .rows_affected()
            > 0)
    }
    async fn correct(
        &self,
        c: &Correction,
        expected_revision: usize,
    ) -> Result<bool, PersistenceError> {
        let expected_revision = expected_revision as i64;
        let data = encode(c)?;
        let result = sqlx::query_file!(
            "src/speakers/correct.sql",
            c.id,
            c.segment_id,
            c.profile_id,
            data,
            expected_revision
        )
        .execute(&self.pool)
        .await
        .map_err(PersistenceError::new)?;
        Ok(result.rows_affected() > 0)
    }
}

impl SqliteStore {
    async fn suggestion_resolutions(
        &self,
        id: &str,
    ) -> Result<Vec<SuggestionResolution>, PersistenceError> {
        sqlx::query_file!("src/speakers/resolutions.sql", id)
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .iter()
            .map(|r| {
                let mut result: SuggestionResolution = decode(&r.data)?;
                result.profile_id = r.profile_id.clone();
                Ok(result)
            })
            .collect()
    }
}

#[async_trait]
impl parakeet_application::speakers::RecordingEnrollmentStore for SqliteStore {
    async fn enrollment_track(
        &self,
        recording_id: &str,
        track_id: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        enrollment_track(&mut db, recording_id, track_id).await
    }

    async fn save_recording_example(
        &self,
        example: &VoiceExample,
        expected_track: &AudioTrack,
    ) -> Result<bool, PersistenceError> {
        if expected_track.id != example.track_id
            || expected_track.recording_id != example.recording_id
        {
            return Ok(false);
        }
        // Hold the writer only for the exact locator comparison and insert.
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        if enrollment_track(&mut tx, &example.recording_id, &example.track_id)
            .await?
            .as_ref()
            != Some(expected_track)
        {
            return Ok(false);
        }
        insert_example(&mut tx, example).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(true)
    }
}

async fn enrollment_track(
    db: &mut sqlx::SqliteConnection,
    recording_id: &str,
    track_id: &str,
) -> Result<Option<AudioTrack>, PersistenceError> {
    sqlx::query_file_scalar!("src/speakers/enrollment_track.sql", recording_id, track_id)
        .fetch_optional(db)
        .await
        .map_err(PersistenceError::new)?
        .map(|data| decode(&data))
        .transpose()
}

async fn insert_example(
    db: &mut sqlx::SqliteConnection,
    example: &VoiceExample,
) -> Result<(), PersistenceError> {
    let data = encode(example)?;
    sqlx::query_file!(
        "src/speakers/enroll.sql",
        example.id,
        example.profile_id,
        data
    )
    .execute(db)
    .await
    .map_err(PersistenceError::new)?;
    Ok(())
}
