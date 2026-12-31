use super::*;
use async_trait::async_trait;
use futures_util::TryStreamExt;
use jesinia_application::transcripts::{
    RecordingOriginal, TranscriptAvailability, TranscriptSelection, TranscriptSelectionQueries,
};
use sqlx::SqliteConnection;

#[async_trait]
impl jesinia_application::audio_locations::AudioLocationWrites for SqliteStore {
    async fn replace_locator(
        &self,
        expected: &AudioTrack,
        replacement: &AudioTrack,
    ) -> Result<bool, PersistenceError> {
        if expected.id != replacement.id || expected.recording_id != replacement.recording_id {
            return Err(PersistenceError::new(std::io::Error::other(
                "relink cannot change source identity",
            )));
        }
        let old = encode(expected)?;
        let next = encode(replacement)?;
        Ok(
            sqlx::query_file!("src/library/relink.sql", expected.id, old, next)
                .execute(&self.pool)
                .await
                .map_err(PersistenceError::new)?
                .rows_affected()
                == 1,
        )
    }
}
struct RecordingRow {
    id: String,
    source_key: String,
    source_kind: String,
    source_title: String,
    title_override: Option<String>,
    generated_title: Option<String>,
    created_at: String,
    duration_ms: Option<i64>,
    metadata: String,
}
impl RecordingRow {
    fn domain(self) -> Result<Recording, PersistenceError> {
        Ok(Recording {
            id: self.id,
            source_key: self.source_key,
            source_kind: self.source_kind,
            source_title: self.source_title,
            title_override: self.title_override,
            generated_title: self.generated_title,
            created_at: self.created_at,
            duration_ms: self.duration_ms,
            metadata: decode(&self.metadata)?,
        })
    }
}
#[async_trait]
impl RecordingListEntryQueries for SqliteStore {
    async fn recording_list_entry(
        &self,
        id: &str,
        search: Option<&str>,
    ) -> Result<Option<RecordingListEntry>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let Some(row) = sqlx::query_file_as!(RecordingRow, "src/library/get.sql", id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(PersistenceError::new)?
        else {
            return Ok(None);
        };
        let matches_search = match search {
            Some(search) => sqlx::query_file_scalar!("src/library/matches_search.sql", id, search)
                .fetch_one(&mut *tx)
                .await
                .map_err(PersistenceError::new)?,
            None => true,
        };
        let recording = row.domain()?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(Some(RecordingListEntry {
            recording,
            matches_search,
        }))
    }
}
#[async_trait]
impl jesinia_application::source_labels::LabeledSegmentQueries for SqliteStore {
    async fn batch_labeled_segments(
        &self,
        recording_id: &str,
    ) -> Result<Vec<TranscriptSegment>, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        labeled_segments(&mut db, recording_id).await
    }
}

pub(crate) async fn labeled_segments(
    db: &mut SqliteConnection,
    recording_id: &str,
) -> Result<Vec<TranscriptSegment>, PersistenceError> {
    sqlx::query_file!("src/library/batch_labeled_segments.sql", recording_id)
        .fetch_all(db)
        .await
        .map_err(PersistenceError::new)?
        .iter()
        .map(|row| decode(&row.data))
        .collect()
}

#[async_trait]
impl LibraryQueries for SqliteStore {
    async fn list(&self, search: Option<&str>) -> Result<Vec<Recording>, PersistenceError> {
        sqlx::query_file_as!(RecordingRow, "src/library/list.sql", search)
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .into_iter()
            .map(RecordingRow::domain)
            .collect()
    }
    async fn detail(&self, id: &str) -> Result<Option<RecordingDetail>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let detail = retained_detail(&mut tx, id).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(detail)
    }
}

/// Read one recording's retained records on the caller's transaction.
pub(crate) async fn retained_detail(
    tx: &mut SqliteConnection,
    id: &str,
) -> Result<Option<RecordingDetail>, PersistenceError> {
    let Some(recording) = sqlx::query_file_as!(RecordingRow, "src/library/get.sql", id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(PersistenceError::new)?
    else {
        return Ok(None);
    };
    let tracks = sqlx::query_file!("src/library/tracks.sql", id)
        .fetch_all(&mut *tx)
        .await
        .map_err(PersistenceError::new)?
        .iter()
        .map(|r| decode(&r.data))
        .collect::<Result<_, _>>()?;
    let mut segments = selected_segments(&mut *tx, id, "current").await?;
    // Keep untimed rows last without making SQLite sort full JSON payloads.
    segments.sort_unstable_by(|a, b| {
        (a.start_ms.is_none(), a.start_ms, a.ordinal, &a.id).cmp(&(
            b.start_ms.is_none(),
            b.start_ms,
            b.ordinal,
            &b.id,
        ))
    });
    let runs = sqlx::query_file!("src/runs/list.sql", id)
        .fetch_all(&mut *tx)
        .await
        .map_err(PersistenceError::new)?
        .iter()
        .map(|r| decode(&r.data))
        .collect::<Result<_, _>>()?;
    let corrections = sqlx::query_file!("src/library/corrections.sql", id)
        .fetch_all(&mut *tx)
        .await
        .map_err(PersistenceError::new)?
        .iter()
        .map(|r| {
            let mut c: Correction = decode(&r.data)?;
            c.profile_id = r.profile_id.clone();
            Ok(c)
        })
        .collect::<Result<_, PersistenceError>>()?;
    let detail = RecordingDetail {
        recording: recording.domain()?,
        tracks,
        segments,
        runs,
        corrections,
        attributions: vec![],
        word_attributions: vec![],
        unmapped_corrected_segments: vec![],
        transcript_revision: sqlx::query_file_scalar!("src/library/transcript_revision.sql", id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(PersistenceError::new)?
            .unwrap_or_default(),
    };
    Ok(Some(detail))
}

async fn selected_segments(
    connection: &mut SqliteConnection,
    id: &str,
    slot: &str,
) -> Result<Vec<TranscriptSegment>, PersistenceError> {
    // Decode as rows arrive so a long meeting never needs a second full
    // transcript of serialized segments alongside the reader's data.
    let mut rows = sqlx::query_file_scalar!("src/library/segments.sql", id, slot).fetch(connection);
    let mut segments = Vec::new();
    while let Some(data) = rows.try_next().await.map_err(PersistenceError::new)? {
        segments.push(decode(&data)?);
    }
    Ok(segments)
}

fn availability(selected: bool, has_segments: bool) -> TranscriptAvailability {
    match (selected, has_segments) {
        (_, true) => TranscriptAvailability::HasSegments,
        (true, false) => TranscriptAvailability::Empty,
        (false, false) => TranscriptAvailability::Absent,
    }
}

pub(crate) async fn selection(
    connection: &mut SqliteConnection,
    id: &str,
) -> Result<Option<TranscriptSelection>, PersistenceError> {
    Ok(
        sqlx::query_file!("src/library/transcript_selection.sql", id)
            .fetch_optional(connection)
            .await
            .map_err(PersistenceError::new)?
            .map(|row| TranscriptSelection {
                revision: row.revision,
                correction_sequence: row.correction_sequence,
                current_ambiguous: row.current_ambiguous,
                history_ambiguous: row.history_ambiguous,
                current: availability(row.current_selected, row.current_has_segments),
                original: availability(row.original_selected, row.original_has_segments),
            }),
    )
}

#[async_trait]
impl TranscriptSelectionQueries for SqliteStore {
    async fn transcript_selection(
        &self,
        id: &str,
    ) -> Result<Option<TranscriptSelection>, PersistenceError> {
        let mut connection = self.pool.acquire().await.map_err(PersistenceError::new)?;
        selection(&mut connection, id).await
    }

    async fn original_transcript(
        &self,
        id: &str,
    ) -> Result<Option<RecordingOriginal>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let Some(selection) = selection(&mut tx, id).await? else {
            return Ok(None);
        };
        let segments = match selection.original {
            TranscriptAvailability::Absent => None,
            TranscriptAvailability::Empty => Some(Vec::new()),
            TranscriptAvailability::HasSegments => {
                let mut segments = selected_segments(&mut tx, id, "original").await?;
                order_segments(&mut segments);
                Some(segments)
            }
        };
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(Some(RecordingOriginal {
            selection,
            segments,
        }))
    }
}

#[async_trait]
impl LibraryWrites for SqliteStore {
    async fn import(&self, b: &ImportBundle) -> Result<bool, PersistenceError> {
        let r = &b.recording;
        let metadata = encode(&r.metadata)?;
        let original = encode(&b.original)?;
        // One logical import publication: no partially imported recording is visible.
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let result = sqlx::query_file!(
            "src/library/import.sql",
            r.id,
            r.source_key,
            r.source_kind,
            r.source_title,
            r.title_override,
            r.created_at,
            r.duration_ms,
            metadata,
            original
        )
        .execute(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
        if result.rows_affected() == 0 {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(false);
        }
        for t in &b.tracks {
            if t.recording_id != r.id {
                return Err(PersistenceError::new(std::io::Error::other(
                    "import track belongs to another recording",
                )));
            }
            let data = encode(t)?;
            sqlx::query_file!("src/library/track.sql", t.id, t.recording_id, data)
                .execute(&mut *tx)
                .await
                .map_err(PersistenceError::new)?;
        }
        for s in &b.segments {
            if s.recording_id != r.id {
                return Err(PersistenceError::new(std::io::Error::other(
                    "import segment belongs to another recording",
                )));
            }
            let data = encode(s)?;
            let ordinal = s.ordinal as i64;
            sqlx::query_file!(
                "src/library/segment.sql",
                s.id,
                s.recording_id,
                s.run_id,
                s.start_ms,
                ordinal,
                data
            )
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
        }
        sqlx::query_file!("src/library/initialize_transcript.sql", r.id)
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
        sqlx::query_file!("src/library/select_imported_transcript.sql", r.id)
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(true)
    }
    async fn rename(&self, id: &str, title: &str) -> Result<bool, PersistenceError> {
        Ok(sqlx::query_file!("src/library/rename.sql", id, title)
            .execute(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .rows_affected()
            > 0)
    }
}
