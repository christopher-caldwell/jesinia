use super::*;
use parakeet_application::{
    jobs::OWNERSHIP_PROTOCOL, processing::RunProcessingInput, processing_control::CONTROL_PROTOCOL,
    transcripts::*,
};

use TranscriptCandidateError::{Conflict, Invalid, NotFound};

mod decisions;

struct CandidateContext {
    revision: i64,
    can_initialize: bool,
    tracks: Vec<AudioTrack>,
    missing_planned_source: bool,
}

impl CandidateContext {
    fn covers_recording<'a>(&self, track_ids: impl Iterator<Item = &'a str>) -> bool {
        !self.missing_planned_source
            && self
                .tracks
                .iter()
                .map(|track| track.id.as_str())
                .eq(track_ids)
    }

    fn inventory_matches(&self, candidate: &TranscriptCandidate) -> bool {
        (!candidate.whole_recording
            || self.covers_recording(
                candidate
                    .sources
                    .iter()
                    .map(|source| source.track_id.as_str()),
            ))
            && candidate
                .sources
                .iter()
                .all(|source| self.tracks.iter().any(|track| track.id == source.track_id))
    }
}

async fn context(
    db: &mut SqliteConnection,
    recording_id: &str,
) -> Result<Option<CandidateContext>, PersistenceError> {
    let Some(row) = sqlx::query_file!("src/runs/candidates/context.sql", recording_id)
        .fetch_optional(&mut *db)
        .await
        .map_err(PersistenceError::new)?
    else {
        return Ok(None);
    };
    let metadata: serde_json::Value = decode(&row.metadata)?;
    let tracks = sqlx::query_file!("src/runs/candidates/inventory.sql", recording_id)
        .fetch_all(db)
        .await
        .map_err(PersistenceError::new)?
        .iter()
        .map(|row| decode::<AudioTrack>(&row.data))
        .collect::<Result<Vec<_>, _>>()?;
    let plan = &metadata["meeting_finalization"];
    let missing_planned_source = !plan.is_null()
        && plan["track_ids"].as_array().is_none_or(|ids| {
            ids.iter()
                .any(|id| !tracks.iter().any(|track| id.as_str() == Some(&track.id)))
        });
    Ok(Some(CandidateContext {
        revision: row.revision,
        can_initialize: row.can_initialize,
        tracks,
        missing_planned_source,
    }))
}

fn refresh_state(candidate: &mut TranscriptCandidate, context: &CandidateContext) {
    let fresh = context.revision == candidate.base_revision && context.inventory_matches(candidate);
    candidate.state = candidate_state(fresh, candidate.whole_recording, &candidate.sources);
}

async fn candidate(
    db: &mut SqliteConnection,
    recording_id: &str,
    context: &CandidateContext,
) -> Result<Option<TranscriptCandidate>, PersistenceError> {
    let Some(row) = sqlx::query_file!("src/runs/candidates/get.sql", recording_id)
        .fetch_optional(&mut *db)
        .await
        .map_err(PersistenceError::new)?
    else {
        return Ok(None);
    };
    let mut candidate = TranscriptCandidate {
        sources: sqlx::query_file_as!(CandidateSource, "src/runs/candidates/sources.sql", row.id)
            .fetch_all(db)
            .await
            .map_err(PersistenceError::new)?,
        id: row.id,
        recording_id: recording_id.into(),
        base_revision: row.base_revision,
        model: row.model,
        model_revision: row.model_revision,
        whole_recording: row.whole_recording,
        state: CandidateState::Staging,
    };
    refresh_state(&mut candidate, context);
    Ok(Some(candidate))
}

async fn owned_candidate(
    db: &mut SqliteConnection,
    recording_id: &str,
    owner: &CandidateRunOwner,
) -> Result<(TranscriptCandidate, CandidateContext, usize), TranscriptCandidateError> {
    let context = context(db, recording_id).await?.ok_or(NotFound)?;
    let candidate = candidate(db, recording_id, &context)
        .await?
        .filter(|candidate| candidate.id == owner.candidate_id)
        .ok_or(NotFound)?;
    let source = candidate
        .sources
        .iter()
        .position(|s| s.track_id == owner.track_id)
        .ok_or(Invalid("attempt track is outside expected sources"))?;
    Ok((candidate, context, source))
}

async fn stored_run(
    db: &mut SqliteConnection,
    run_id: &str,
) -> Result<ProcessingRun, TranscriptCandidateError> {
    let row = sqlx::query_file!("src/runs/get.sql", run_id)
        .fetch_optional(db)
        .await
        .map_err(PersistenceError::new)?
        .ok_or(NotFound)?;
    Ok(decode(&row.data)?)
}

fn request(run: &ProcessingRun) -> Result<RunProcessingInput, TranscriptCandidateError> {
    let raw = &run.configuration["request"];
    let request: RunProcessingInput = serde_json::from_value(raw.clone())
        .map_err(|_| Invalid("run requires a reproducible speech request"))?;
    if raw.get("duration_ms").is_none()
        || request.recording_id != run.recording_id
        || request.model != run.model
        || run.configuration["track"]["id"].as_str() != Some(&request.track_id)
        || request.start_ms < 0
        || request
            .duration_ms
            .is_some_and(|duration| duration <= 0 || duration > 7_200_000)
        || request
            .start_ms
            .checked_add(request.duration_ms.unwrap_or(0))
            .is_none()
    {
        return Err(Invalid(
            "speech request must match run provenance and have explicit valid bounds",
        ));
    }
    Ok(request)
}

pub(crate) async fn current_publication(
    db: &mut SqliteConnection,
    recording_id: &str,
    candidate_id: &str,
) -> Result<Option<CurrentCandidatePublication>, PersistenceError> {
    sqlx::query_file_as!(
        CurrentCandidatePublication,
        "src/runs/candidates/current_publication.sql",
        recording_id,
        candidate_id
    )
    .fetch_optional(db)
    .await
    .map_err(PersistenceError::new)
}

#[async_trait]
impl TranscriptCandidateQueries for SqliteStore {
    async fn transcript_candidate(
        &self,
        recording_id: &str,
    ) -> Result<Option<TranscriptCandidate>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let result = match context(&mut tx, recording_id).await? {
            Some(context) => candidate(&mut tx, recording_id, &context).await?,
            None => None,
        };
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(result)
    }

    async fn current_candidate_publication(
        &self,
        recording_id: &str,
        candidate_id: &str,
    ) -> Result<Option<CurrentCandidatePublication>, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        current_publication(&mut db, recording_id, candidate_id).await
    }

    async fn candidate_run_segments(
        &self,
        owner: &CandidateRunOwner,
        run_id: &str,
    ) -> Result<Option<Vec<TranscriptSegment>>, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        attempt_segments(&mut db, owner, run_id).await
    }
}

async fn attempt_segments(
    db: &mut SqliteConnection,
    owner: &CandidateRunOwner,
    run_id: &str,
) -> Result<Option<Vec<TranscriptSegment>>, PersistenceError> {
    let rows = sqlx::query_file!(
        "src/runs/candidates/segments.sql",
        owner.candidate_id,
        owner.track_id,
        run_id
    )
    .fetch_all(db)
    .await
    .map_err(PersistenceError::new)?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut segments = rows
        .iter()
        .filter_map(|row| row.data.as_deref())
        .map(decode)
        .collect::<Result<Vec<_>, _>>()?;
    order_segments(&mut segments);
    Ok(Some(segments))
}

#[async_trait]
impl TranscriptCandidateWrites for SqliteStore {
    async fn create_transcript_candidate(
        &self,
        input: &CreateTranscriptCandidate,
    ) -> Result<TranscriptCandidate, TranscriptCandidateError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let created = create_candidate(&mut tx, input).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(created)
    }

    async fn create_and_start_candidate_run(
        &self,
        input: &CreateTranscriptCandidate,
        run: &ProcessingRun,
    ) -> Result<(CandidateRunOwner, ProcessingRun), TranscriptCandidateError> {
        if input.recording_id != run.recording_id {
            return Err(Invalid("attempt belongs to a different recording"));
        }
        let track_id = request(run)?.track_id;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let candidate = create_candidate(&mut tx, input).await?;
        let owner = CandidateRunOwner {
            candidate_id: candidate.id,
            track_id,
        };
        let started = start_attempt(&mut tx, &owner, run, None).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok((owner, started))
    }

    async fn start_candidate_run(
        &self,
        owner: &CandidateRunOwner,
        run: &ProcessingRun,
        retry_of: Option<&str>,
    ) -> Result<ProcessingRun, TranscriptCandidateError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let started = start_attempt(&mut tx, owner, run, retry_of).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(started)
    }

    async fn finish_candidate_run(
        &self,
        owner: &CandidateRunOwner,
        run: &ProcessingRun,
        segments: &[TranscriptSegment],
    ) -> Result<CandidateSettlement, TranscriptCandidateError> {
        if !matches!(run.status.as_str(), "completed" | "failed" | "interrupted")
            || run
                .completed_at
                .as_deref()
                .is_none_or(|at| at.trim().is_empty())
            || (run.status != "completed" && !segments.is_empty())
        {
            return Err(Invalid(
                "settlement requires terminal data; only completion can add source segments",
            ));
        }
        if segments.iter().any(|segment| {
            segment.track_id.as_deref() != Some(&owner.track_id)
                || segment.recording_id != run.recording_id
                || segment.run_id != run.id
                || segment.validate().is_err()
        }) {
            return Err(Invalid(
                "segments must belong to this attempt and have valid timing",
            ));
        }

        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let (mut candidate, context, index) =
            owned_candidate(&mut tx, &run.recording_id, owner).await?;
        let source = &mut candidate.sources[index];
        if source.run_id.as_deref() != Some(&run.id) || source.status.as_deref() != Some("running")
        {
            return Err(Conflict("attempt no longer owns the running source slot"));
        }

        let mut stored = stored_run(&mut tx, &run.id).await?;
        if !stored.configuration["cancellation_requested_at"].is_null()
            && run.status != "interrupted"
        {
            return Err(Conflict(
                "cancellation was requested; settle as interrupted",
            ));
        }
        stored.status.clone_from(&run.status);
        stored.completed_at.clone_from(&run.completed_at);
        stored.result.clone_from(&run.result);
        stored.error.clone_from(&run.error);
        let data = encode(&stored)?;
        let updated =
            sqlx::query_file!("src/runs/finish.sql", stored.id, stored.status, data, true)
                .fetch_optional(&mut *tx)
                .await
                .map_err(PersistenceError::new)?;
        if updated.is_none() {
            return Err(Conflict("attempt no longer owns the running source slot"));
        }
        insert_run_segments(&mut tx, &stored.recording_id, &stored.id, segments).await?;
        source.status = Some(stored.status.clone());
        if usable_candidate_source(&request(&stored)?, &stored, segments) {
            sqlx::query_file!(
                "src/runs/candidates/record_usable.sql",
                owner.candidate_id,
                owner.track_id,
                stored.id
            )
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
            source.usable_full_source = true;
        }
        refresh_state(&mut candidate, &context);
        let result = if candidate.state == CandidateState::Ready && context.can_initialize {
            let revision = sqlx::query_file_scalar!(
                "src/runs/candidates/advance.sql",
                candidate.recording_id,
                candidate.base_revision
            )
            .fetch_optional(&mut *tx)
            .await
            .map_err(PersistenceError::new)?
            .ok_or(Conflict("selection revision changed"))?;
            sqlx::query_file!("src/runs/candidates/publish.sql", candidate.id)
                .execute(&mut *tx)
                .await
                .map_err(PersistenceError::new)?;
            let run_ids: Vec<_> = candidate
                .sources
                .iter()
                .filter_map(|source| source.run_id.as_deref())
                .collect();
            let receipt = encode(&serde_json::json!({ "revision": revision, "run_ids": run_ids }))?;
            sqlx::query_file!(
                "src/runs/candidates/record_initialization.sql",
                stored.id,
                receipt
            )
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
            remove_candidate(&mut tx, &candidate.recording_id, &candidate.id).await?;
            CandidateSettlement::Initialized { revision }
        } else {
            CandidateSettlement::Staged(candidate.state)
        };
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(result)
    }
}

async fn create_candidate(
    db: &mut SqliteConnection,
    input: &CreateTranscriptCandidate,
) -> Result<TranscriptCandidate, TranscriptCandidateError> {
    let mut track_ids = input.track_ids.clone();
    track_ids.sort_unstable();
    if track_ids.is_empty()
        || track_ids.windows(2).any(|ids| ids[0] == ids[1])
        || input.model.trim().is_empty()
        || input.model_revision.trim().is_empty()
    {
        return Err(Invalid(
            "unique expected sources and a pinned model revision are required",
        ));
    }
    let recording_id = &input.recording_id;
    let context = context(db, recording_id).await?.ok_or(NotFound)?;
    if context.revision != input.expected_revision {
        return Err(Conflict("selection revision changed"));
    }
    if track_ids
        .iter()
        .any(|id| !context.tracks.iter().any(|track| &track.id == id))
    {
        return Err(Invalid(
            "expected source is not in the recording's source inventory",
        ));
    }
    if candidate(db, recording_id, &context).await?.is_some() {
        return Err(Conflict("recording already has a transcript candidate"));
    }

    let id = new_id();
    let whole_recording = context.covers_recording(track_ids.iter().map(String::as_str));
    sqlx::query_file!(
        "src/runs/candidates/create.sql",
        recording_id,
        id,
        context.revision,
        input.model,
        input.model_revision,
        whole_recording
    )
    .execute(&mut *db)
    .await
    .map_err(PersistenceError::new)?;
    for track_id in &track_ids {
        sqlx::query_file!(
            "src/runs/candidates/create_source.sql",
            recording_id,
            id,
            track_id
        )
        .execute(&mut *db)
        .await
        .map_err(PersistenceError::new)?;
    }
    let created = candidate(db, recording_id, &context)
        .await?
        .ok_or(NotFound)?;
    Ok(created)
}

async fn start_attempt(
    db: &mut SqliteConnection,
    owner: &CandidateRunOwner,
    run: &ProcessingRun,
    retry_of: Option<&str>,
) -> Result<ProcessingRun, TranscriptCandidateError> {
    let speech_request = request(run)?;
    if run.id.trim().is_empty()
        || run.kind != "transcription"
        || run.status != "running"
        || run.completed_at.is_some()
        || run.error.is_some()
        || !run.configuration[TRANSCRIPT_CANDIDATE_KEY].is_null()
        || !run.configuration["transcript_initialization"].is_null()
        || !run.configuration["cancellation_requested_at"].is_null()
        || speech_request.track_id != owner.track_id
        || run.configuration["ownership_protocol"] != OWNERSHIP_PROTOCOL
        || run.configuration["control_protocol"] != CONTROL_PROTOCOL
    {
        return Err(Invalid(
            "candidate attempt requires a new owned running transcription for its source",
        ));
    }
    let (candidate, context, index) = owned_candidate(db, &run.recording_id, owner).await?;
    if candidate.state == CandidateState::Stale {
        return Err(Conflict(
            "candidate is stale; discard it before starting new work",
        ));
    }
    if run.model != candidate.model || run.model_revision != candidate.model_revision {
        return Err(Conflict("attempt model or revision changed"));
    }
    if !context
        .tracks
        .iter()
        .any(|track| track.id == owner.track_id && track.available)
    {
        return Err(Conflict("source is unavailable"));
    }
    if let Some(peer) = candidate
        .sources
        .iter()
        .find_map(|source| source.run_id.as_deref())
    {
        let peer = stored_run(db, peer).await?;
        if ["meeting_finalization_id", "meeting_analysis_id"]
            .iter()
            .any(|key| peer.configuration[*key] != run.configuration[*key])
        {
            return Err(Conflict("attempt belongs to a different workflow"));
        }
    }
    let source = &candidate.sources[index];
    match (source.run_id.as_deref(), retry_of, source.status.as_deref()) {
        (None, None, None) => {}
        (Some(current), Some(prior), Some("failed" | "interrupted")) if current == prior => {
            let stored = stored_run(db, prior).await?;
            if request(&stored)? != speech_request
                || stored.configuration["checkpoint_source_sha256"]
                    != run.configuration["checkpoint_source_sha256"]
            {
                return Err(Conflict("retry must use the same source request"));
            }
        }
        _ => return Err(Conflict("source slot or retry predecessor changed")),
    }

    let mut run = run.clone();
    run.configuration[TRANSCRIPT_CANDIDATE_KEY] = serde_json::json!(owner);
    if let Some(prior) = retry_of {
        run.configuration["retry_of_run_id"] = serde_json::json!(prior);
    }
    insert_run(db, &run).await?;
    sqlx::query_file!(
        "src/runs/candidates/attach.sql",
        owner.candidate_id,
        owner.track_id,
        run.id
    )
    .execute(&mut *db)
    .await
    .map_err(PersistenceError::new)?;
    Ok(run)
}

async fn remove_candidate(
    db: &mut SqliteConnection,
    recording_id: &str,
    candidate_id: &str,
) -> Result<bool, PersistenceError> {
    Ok(sqlx::query_file!(
        "src/runs/candidates/discard.sql",
        recording_id,
        candidate_id
    )
    .execute(db)
    .await
    .map_err(PersistenceError::new)?
    .rows_affected()
        == 1)
}
