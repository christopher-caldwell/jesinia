use super::*;
use async_trait::async_trait;
use jesinia_application::speakers::{
    EnrollmentTransactions, EnrollmentUnit, RecordingEnrollmentStore, ReviewedCorrectionStore,
    SpeakerQueries, SpeakerSuggestion, SpeakerWrites, SuggestionDecisionStore,
    SuggestionResolution, VoiceExampleCount,
};
#[async_trait]
impl SpeakerQueries for SqliteStore {
    async fn suggestion(&self, id: &str) -> Result<Option<SpeakerSuggestion>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let suggestion = suggestion_record(&mut tx, id).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(suggestion)
    }
    async fn suggestions(
        &self,
        recording: Option<&str>,
    ) -> Result<Vec<SpeakerSuggestion>, PersistenceError> {
        let rows = sqlx::query_file!("src/speakers/suggestions.sql", recording)
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        let mut output = vec![];
        for row in rows {
            let mut suggestion: SpeakerSuggestion = decode(&row.data)?;
            suggestion.resolutions = suggestion_resolutions(&mut db, &suggestion.id).await?;
            output.push(suggestion);
        }
        Ok(output)
    }
    async fn profiles(&self) -> Result<Vec<SpeakerProfile>, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        profile_records(&mut db).await
    }
    async fn example_counts(&self) -> Result<Vec<VoiceExampleCount>, PersistenceError> {
        sqlx::query_file!("src/speakers/example_counts.sql")
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .into_iter()
            .map(|row| {
                Ok(VoiceExampleCount {
                    profile_id: row.profile_id,
                    examples: usize::try_from(row.examples).map_err(PersistenceError::new)?,
                    recordings: usize::try_from(row.recordings).map_err(PersistenceError::new)?,
                })
            })
            .collect()
    }
    async fn examples(&self, profile: Option<&str>) -> Result<Vec<VoiceExample>, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        example_records(&mut db, profile).await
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
        insert_example(&mut db, e).await.map(|_| ())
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

async fn suggestion_record(
    db: &mut sqlx::SqliteConnection,
    id: &str,
) -> Result<Option<SpeakerSuggestion>, PersistenceError> {
    let Some(row) = sqlx::query_file!("src/speakers/suggestion.sql", id)
        .fetch_optional(&mut *db)
        .await
        .map_err(PersistenceError::new)?
    else {
        return Ok(None);
    };
    let mut suggestion: SpeakerSuggestion = decode(&row.data)?;
    suggestion.resolutions = suggestion_resolutions(db, id).await?;
    Ok(Some(suggestion))
}

async fn suggestion_resolutions(
    db: &mut sqlx::SqliteConnection,
    id: &str,
) -> Result<Vec<SuggestionResolution>, PersistenceError> {
    sqlx::query_file!("src/speakers/resolutions.sql", id)
        .fetch_all(db)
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

async fn example_records(
    db: &mut sqlx::SqliteConnection,
    profile: Option<&str>,
) -> Result<Vec<VoiceExample>, PersistenceError> {
    sqlx::query_file!("src/speakers/examples.sql", profile)
        .fetch_all(db)
        .await
        .map_err(PersistenceError::new)?
        .iter()
        .map(|r| decode(&r.data))
        .collect()
}

async fn profile_records(
    db: &mut sqlx::SqliteConnection,
) -> Result<Vec<SpeakerProfile>, PersistenceError> {
    Ok(sqlx::query_file!("src/speakers/list.sql")
        .fetch_all(db)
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

pub struct SqliteEnrollmentUnit {
    transaction: sqlx::Transaction<'static, sqlx::Sqlite>,
}

#[async_trait]
impl EnrollmentUnit for SqliteEnrollmentUnit {
    async fn commit(self) -> Result<(), PersistenceError> {
        self.transaction
            .commit()
            .await
            .map_err(PersistenceError::new)
    }
}

#[async_trait]
impl EnrollmentTransactions for SqliteStore {
    type Unit = SqliteEnrollmentUnit;

    async fn begin_enrollment(&self) -> Result<Self::Unit, PersistenceError> {
        // Take the writer before the first read so nothing read here can change.
        Ok(SqliteEnrollmentUnit {
            transaction: self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(PersistenceError::new)?,
        })
    }
}

#[async_trait]
impl RecordingEnrollmentStore<SqliteEnrollmentUnit> for SqliteStore {
    async fn enrollment_track(
        &self,
        recording_id: &str,
        track_id: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        enrollment_track(&mut db, recording_id, track_id).await
    }

    async fn held_track(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        recording_id: &str,
        track_id: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError> {
        enrollment_track(&mut unit.transaction, recording_id, track_id).await
    }

    async fn held_detail(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        recording_id: &str,
    ) -> Result<Option<RecordingDetail>, PersistenceError> {
        crate::library::retained_detail(&mut unit.transaction, recording_id).await
    }

    async fn held_labeled_segments(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        recording_id: &str,
    ) -> Result<Vec<TranscriptSegment>, PersistenceError> {
        crate::library::labeled_segments(&mut unit.transaction, recording_id).await
    }

    async fn held_examples(
        &self,
        unit: &mut SqliteEnrollmentUnit,
    ) -> Result<Vec<VoiceExample>, PersistenceError> {
        example_records(&mut unit.transaction, None).await
    }

    async fn insert_recording_example(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        example: &VoiceExample,
    ) -> Result<VoiceExample, PersistenceError> {
        if insert_example(&mut unit.transaction, example).await? {
            return Ok(example.clone());
        }
        let data = sqlx::query_file_scalar!("src/speakers/example_by_id.sql", example.id)
            .fetch_one(&mut *unit.transaction)
            .await
            .map_err(PersistenceError::new)?;
        decode(&data)
    }
}

#[async_trait]
impl ReviewedCorrectionStore<SqliteEnrollmentUnit> for SqliteStore {
    async fn held_profiles(
        &self,
        unit: &mut SqliteEnrollmentUnit,
    ) -> Result<Vec<SpeakerProfile>, PersistenceError> {
        profile_records(&mut unit.transaction).await
    }

    async fn insert_held_correction(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        c: &Correction,
        expected_revision: usize,
    ) -> Result<bool, PersistenceError> {
        let data = encode(c)?;
        let expected_revision = expected_revision as i64;
        let result = sqlx::query_file!(
            "src/speakers/correct.sql",
            c.id,
            c.segment_id,
            c.profile_id,
            data,
            expected_revision
        )
        .execute(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?;
        Ok(result.rows_affected() == 1)
    }
}

#[async_trait]
impl SuggestionDecisionStore<SqliteEnrollmentUnit> for SqliteStore {
    async fn held_suggestion(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        id: &str,
    ) -> Result<Option<SpeakerSuggestion>, PersistenceError> {
        suggestion_record(&mut unit.transaction, id).await
    }

    async fn insert_resolution(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        r: &SuggestionResolution,
        expected_revision: usize,
    ) -> Result<bool, PersistenceError> {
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
        .execute(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?;
        Ok(result.rows_affected() == 1)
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
) -> Result<bool, PersistenceError> {
    let data = encode(example)?;
    let result = sqlx::query_file!(
        "src/speakers/enroll.sql",
        example.id,
        example.profile_id,
        data
    )
    .execute(db)
    .await
    .map_err(PersistenceError::new)?;
    Ok(result.rows_affected() == 1)
}
