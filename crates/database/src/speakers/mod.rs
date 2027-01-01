use super::*;
use async_trait::async_trait;
use jesinia_application::speakers::{
    EnrollmentTransactions, EnrollmentUnit, ExampleAudioLink, ExampleSource, RecordedExample,
    RecordingEnrollmentStore, ReviewedCorrectionStore, SpeakerQueries, SpeakerSuggestion,
    SpeakerWrites, SuggestionDecisionStore, SuggestionResolution, VoiceExampleCount,
};
mod queue;
mod rematch;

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
    async fn me(&self) -> Result<Option<String>, PersistenceError> {
        Ok(sqlx::query_file!("src/speakers/me.sql")
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .map(|row| row.profile_id))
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
    async fn example_audio_links(
        &self,
        recording_id: &str,
    ) -> Result<Vec<ExampleAudioLink>, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        example_audio_links(&mut db, recording_id).await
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
    async fn mark_me(&self, id: &str) -> Result<bool, PersistenceError> {
        Ok(sqlx::query_file!("src/speakers/mark_me.sql", id)
            .execute(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .rows_affected()
            > 0)
    }
    async fn clear_me(&self, id: &str) -> Result<(), PersistenceError> {
        sqlx::query_file!("src/speakers/clear_me.sql", id)
            .execute(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        Ok(())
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
        attributed: Option<&str>,
    ) -> Result<bool, PersistenceError> {
        let mut transaction = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let saved = append_correction(&mut transaction, c, expected_revision, attributed).await?;
        transaction.commit().await.map_err(PersistenceError::new)?;
        Ok(saved)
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

fn malformed_example(id: &str, what: &str) -> PersistenceError {
    PersistenceError::new(std::io::Error::other(format!(
        "saved voice example {id} has invalid {what} metadata"
    )))
}

async fn example_audio_links(
    db: &mut sqlx::SqliteConnection,
    recording_id: &str,
) -> Result<Vec<ExampleAudioLink>, PersistenceError> {
    let rows = sqlx::query_file!("src/speakers/example_audio_links.sql", recording_id)
        .fetch_all(db)
        .await
        .map_err(PersistenceError::new)?;
    let mut links: Vec<ExampleAudioLink> = Vec::new();
    for row in rows {
        if links.last().is_none_or(|link| link.id != row.id) {
            let track_id = match (row.track_id, row.track_in_recording) {
                (Some(id), true) if !id.trim().is_empty() => id,
                _ => return Err(malformed_example(&row.id, "track")),
            };
            let (Some(start_ms), Some(end_ms)) = (row.start_ms, row.end_ms) else {
                return Err(malformed_example(&row.id, "time"));
            };
            if start_ms < 0 || end_ms <= start_ms {
                return Err(malformed_example(&row.id, "time"));
            }
            links.push(ExampleAudioLink {
                id: row.id.clone(),
                profile_id: row.profile_id.clone(),
                recording_id: recording_id.to_owned(),
                track_id,
                start_ms,
                end_ms,
                contributors: vec![],
            });
        }
        if let Some(contributor) = row.contributor.filter(|id| !id.trim().is_empty()) {
            let link = links.last_mut().expect("example link was just appended");
            if !link.contributors.contains(&contributor) {
                link.contributors.push(contributor);
            }
        }
    }
    Ok(links)
}

pub(crate) async fn profile_records(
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

    async fn rollback(self) -> Result<(), PersistenceError> {
        self.transaction
            .rollback()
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

    async fn held_examples_for_profile(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        profile_id: &str,
    ) -> Result<Vec<VoiceExample>, PersistenceError> {
        example_records(&mut unit.transaction, Some(profile_id)).await
    }

    async fn held_example_audio_links(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        recording_id: &str,
    ) -> Result<Vec<ExampleAudioLink>, PersistenceError> {
        example_audio_links(&mut unit.transaction, recording_id).await
    }

    async fn held_example_sources(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        id: &str,
    ) -> Result<Option<Vec<ExampleSource>>, PersistenceError> {
        let rows = sqlx::query_file!("src/speakers/example_sources.sql", id)
            .fetch_all(&mut *unit.transaction)
            .await
            .map_err(PersistenceError::new)?;
        Ok((!rows.is_empty()).then(|| {
            rows.into_iter()
                .filter_map(|row| {
                    row.segment_id
                        .zip(row.decision_id)
                        .map(|(segment_id, decision_id)| ExampleSource {
                            segment_id,
                            decision_id,
                        })
                })
                .collect()
        }))
    }

    async fn insert_recording_example(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        example: &VoiceExample,
        sources: &[ExampleSource],
    ) -> Result<RecordedExample, PersistenceError> {
        if insert_example(&mut unit.transaction, example).await? {
            for source in sources {
                sqlx::query_file!(
                    "src/speakers/link_example_source.sql",
                    example.id,
                    source.segment_id,
                    source.decision_id
                )
                .execute(&mut *unit.transaction)
                .await
                .map_err(PersistenceError::new)?;
            }
            return Ok(RecordedExample {
                example: example.clone(),
                inserted: true,
            });
        }
        if sources.is_empty() {
            sqlx::query_file!("src/speakers/detach_example_source.sql", example.id)
                .execute(&mut *unit.transaction)
                .await
                .map_err(PersistenceError::new)?;
        }
        let data = sqlx::query_file_scalar!("src/speakers/example_by_id.sql", example.id)
            .fetch_one(&mut *unit.transaction)
            .await
            .map_err(PersistenceError::new)?;
        Ok(RecordedExample {
            example: decode(&data)?,
            inserted: false,
        })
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
        attributed: Option<&str>,
    ) -> Result<bool, PersistenceError> {
        append_correction(&mut unit.transaction, c, expected_revision, attributed).await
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

/// The caller's transaction keeps the appended correction and the evidence it
/// retires together.
async fn append_correction(
    db: &mut sqlx::SqliteConnection,
    c: &Correction,
    expected_revision: usize,
    attributed: Option<&str>,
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
    .execute(&mut *db)
    .await
    .map_err(PersistenceError::new)?;
    if result.rows_affected() != 1 {
        return Ok(false);
    }
    sqlx::query_file!(
        "src/speakers/retire_linked_examples.sql",
        c.segment_id,
        attributed
    )
    .execute(db)
    .await
    .map_err(PersistenceError::new)?;
    Ok(true)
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
