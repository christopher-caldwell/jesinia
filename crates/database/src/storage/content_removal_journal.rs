use super::*;
use parakeet_application::storage::content::{audio::MAX_AUDIO_TRACKS_PER_RECORDING, removal::*};

#[async_trait::async_trait]
impl AudioRemovalJournalQueries for SqliteStore {
    async fn audio_removal_journal(
        &self,
        plan_id: &str,
    ) -> Result<Option<AudioRemovalJournal>, PersistenceError> {
        let mut transaction = self.pool.begin().await.map_err(PersistenceError::new)?;
        let journal = load_journal(&mut transaction, plan_id).await?;
        transaction.commit().await.map_err(PersistenceError::new)?;
        Ok(journal)
    }
}

#[async_trait::async_trait]
impl AudioRemovalJournalStore for SqliteStore {
    async fn reserve_audio_removal(
        &self,
        unit: &mut Self::Unit,
        plan: &AudioRemovalPlan,
        at_ms: i64,
    ) -> Result<Option<AudioRemovalJournal>, PersistenceError> {
        let policy = i64::try_from(plan.evidence.revision.policy).map_err(PersistenceError::new)?;
        let generation =
            i64::try_from(plan.evidence.revision.evidence).map_err(PersistenceError::new)?;
        let plan_id = &plan.evidence.id;
        let inserted = sqlx::query_file_scalar!(
            "src/storage/reserve_owned_audio_removal.sql",
            plan_id,
            plan.digest,
            policy,
            generation,
            at_ms
        )
        .fetch_optional(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?;
        if inserted.is_none() {
            return Ok(None);
        }
        load_journal(&mut unit.transaction, plan_id).await
    }

    async fn locked_audio_recovery_snapshot(
        &self,
        unit: &mut Self::Unit,
        evidence: &AudioRemovalEvidence,
    ) -> Result<AudioRecoverySnapshot, PersistenceError> {
        let journal = load_journal(&mut unit.transaction, &evidence.id).await?;
        let revision = super::content_audio::revision(&mut unit.transaction).await?;
        let active_processing = sqlx::query_file_scalar!(
            "src/storage/active_owned_audio_processing.sql",
            evidence.recording_id
        )
        .fetch_one(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?;
        Ok(AudioRecoverySnapshot {
            journal,
            revision,
            active_processing,
        })
    }

    async fn transition_audio_recovery_entry(
        &self,
        unit: &mut Self::Unit,
        plan_id: &str,
        entry: &AudioRecoveryEntry,
        transition: AudioRecoveryTransition,
        at_ms: i64,
    ) -> Result<bool, PersistenceError> {
        let (from, to) = transition.states(entry.state);
        if entry.state != from {
            return Ok(false);
        }
        let ordinal = i64::from(entry.ordinal);
        let from = state_name(from);
        let to = state_name(to);
        Ok(sqlx::query_file_scalar!(
            "src/storage/transition_owned_audio_recovery_entry.sql",
            plan_id,
            ordinal,
            entry.track_id,
            from,
            entry.updated_at_ms,
            to,
            at_ms
        )
        .fetch_optional(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?
        .is_some())
    }
}

pub(super) async fn load_journal(
    connection: &mut sqlx::SqliteConnection,
    plan_id: &str,
) -> Result<Option<AudioRemovalJournal>, PersistenceError> {
    let header = sqlx::query_file!("src/storage/show_owned_audio_removal_intent.sql", plan_id)
        .fetch_optional(&mut *connection)
        .await
        .map_err(PersistenceError::new)?;
    let Some(header) = header else {
        return Ok(None);
    };
    let evidence: AudioRemovalEvidence = decode(&header.evidence)?;
    if evidence.id != plan_id
        || evidence.recording_id != header.recording_id
        || evidence.computed_digest().map_err(PersistenceError::new)? != header.reviewed_digest
        || evidence.tracks.is_empty()
        || evidence.tracks.len() > MAX_AUDIO_TRACKS_PER_RECORDING
    {
        return Err(inconsistent_journal());
    }
    let rows = sqlx::query_file!("src/storage/show_owned_audio_recovery_entries.sql", plan_id)
        .fetch_all(&mut *connection)
        .await
        .map_err(PersistenceError::new)?;
    if rows.len() != evidence.tracks.len() {
        return Err(inconsistent_journal());
    }
    let mut entries = Vec::with_capacity(rows.len());
    for (index, (row, track)) in rows.into_iter().zip(&evidence.tracks).enumerate() {
        let ordinal = index as u32;
        if row.ordinal != i64::from(ordinal)
            || row.track_id != track.track_id
            || row.staging_relative_path != AudioRemovalJournal::staging_path(plan_id, ordinal)
        {
            return Err(inconsistent_journal());
        }
        let state = match row.state.as_str() {
            "pending" => AudioRecoveryState::Pending,
            "moving" => AudioRecoveryState::Moving,
            "staged" => AudioRecoveryState::Staged,
            "needs_attention" => AudioRecoveryState::NeedsAttention,
            _ => return Err(inconsistent_journal()),
        };
        entries.push(AudioRecoveryEntry {
            ordinal,
            track_id: row.track_id,
            staging_relative_path: row.staging_relative_path,
            state,
            updated_at_ms: row.updated_at_ms,
        });
    }
    let payload_releases = load_payload_releases(
        connection,
        plan_id,
        &entries,
        header.settled_at_ms,
        header.released_at_ms,
    )
    .await?;
    Ok(Some(AudioRemovalJournal {
        evidence,
        reviewed_digest: header.reviewed_digest,
        intended_at_ms: header.intended_at_ms,
        restoring_at_ms: header.restoring_at_ms,
        restored_at_ms: header.restored_at_ms,
        settled_at_ms: header.settled_at_ms,
        released_at_ms: header.released_at_ms,
        payload_releases,
        entries,
    }))
}

fn state_name(state: AudioRecoveryState) -> &'static str {
    match state {
        AudioRecoveryState::Pending => "pending",
        AudioRecoveryState::Moving => "moving",
        AudioRecoveryState::Staged => "staged",
        AudioRecoveryState::NeedsAttention => "needs_attention",
    }
}

#[derive(Debug)]
pub(super) struct InvalidAudioJournal;

impl std::fmt::Display for InvalidAudioJournal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("invalid audio removal journal evidence")
    }
}

impl std::error::Error for InvalidAudioJournal {}

fn inconsistent_journal() -> PersistenceError {
    PersistenceError::new(InvalidAudioJournal)
}

#[async_trait::async_trait]
impl AudioRecoveryDiscoveryQueries for SqliteStore {
    async fn audio_recovery_intents(
        &self,
        after_plan_id: Option<&str>,
        limit_with_lookahead: u32,
    ) -> Result<Vec<AudioRecoveryIntentSummary>, PersistenceError> {
        let start = after_plan_id.unwrap_or_default();
        let limit = i64::from(limit_with_lookahead.min(MAX_AUDIO_RECOVERY_PAGE + 1));
        sqlx::query_file!(
            "src/storage/discover_owned_audio_recovery.sql",
            start,
            after_plan_id,
            limit
        )
        .fetch_all(&self.pool)
        .await
        .map_err(PersistenceError::new)
        .map(|rows| {
            rows.into_iter()
                .map(|row| AudioRecoveryIntentSummary {
                    plan_id: row.plan_id,
                    recording_id: row.recording_id,
                    intended_at_ms: row.intended_at_ms,
                })
                .collect()
        })
    }
}

#[async_trait::async_trait]
impl AudioRestorationStore for SqliteStore {
    async fn begin_audio_restoration(
        &self,
        unit: &mut Self::Unit,
        journal: &AudioRemovalJournal,
        at_ms: i64,
    ) -> Result<bool, PersistenceError> {
        Ok(sqlx::query_file_scalar!(
            "src/storage/begin_owned_audio_restoration.sql",
            journal.evidence.id,
            journal.reviewed_digest,
            at_ms
        )
        .fetch_optional(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?
        .is_some())
    }

    async fn finish_audio_restoration(
        &self,
        unit: &mut Self::Unit,
        journal: &AudioRemovalJournal,
        at_ms: i64,
    ) -> Result<Option<i64>, PersistenceError> {
        sqlx::query_file_scalar!(
            "src/storage/finish_owned_audio_restoration.sql",
            journal.evidence.id,
            journal.reviewed_digest,
            at_ms
        )
        .fetch_optional(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)
    }
}

#[async_trait::async_trait]
impl AudioLocatorSettlementStore for SqliteStore {
    async fn settle_owned_audio_locators(
        &self,
        unit: &mut Self::Unit,
        journal: &AudioRemovalJournal,
        at_ms: i64,
    ) -> Result<Option<i64>, PersistenceError> {
        let saved = sqlx::query_file_scalar!(
            "src/storage/settle_owned_audio_locators.sql",
            journal.evidence.id,
            journal.reviewed_digest,
            at_ms
        )
        .fetch_optional(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?;
        if saved.is_none() {
            return Ok(None);
        }
        for track in &journal.evidence.tracks {
            let size = i64::try_from(track.logical_bytes).map_err(PersistenceError::new)?;
            let modified = i64::try_from(track.modified_ns.div_euclid(1_000_000))
                .map_err(PersistenceError::new)?;
            let cleared = sqlx::query_file_scalar!(
                "src/storage/clear_settled_audio_locator.sql",
                journal.evidence.recording_id,
                track.track_id,
                track.saved_path,
                size,
                modified,
                track.sha256,
                "application_owned",
                journal.evidence.id
            )
            .fetch_optional(&mut *unit.transaction)
            .await
            .map_err(PersistenceError::new)?;
            if cleared.is_none() {
                return Ok(None);
            }
        }
        Ok(saved)
    }
}

async fn load_payload_releases(
    connection: &mut sqlx::SqliteConnection,
    plan_id: &str,
    entries: &[AudioRecoveryEntry],
    settled: Option<i64>,
    released: Option<i64>,
) -> Result<Vec<AudioPayloadReleaseEntry>, PersistenceError> {
    let rows = sqlx::query_file!("src/storage/show_owned_audio_payload_releases.sql", plan_id)
        .fetch_all(connection)
        .await
        .map_err(PersistenceError::new)?;
    if rows.len() > entries.len() {
        return Err(inconsistent_journal());
    }
    let count = rows.len();
    let mut completed_through = None;
    let mut releases = Vec::with_capacity(count);
    for (index, row) in rows.into_iter().enumerate() {
        if row.ordinal != index as i64
            || entries[index].state != AudioRecoveryState::Staged
            || settled.is_none_or(|settled| row.intended_at_ms < settled)
        {
            return Err(inconsistent_journal());
        }
        let completion = match (row.outcome.as_deref(), row.completed_at_ms) {
            (None, None) if index + 1 == count => None,
            (Some(name), Some(completed_at_ms)) => {
                let outcome = match name {
                    "verified_unlink" => AudioPayloadReleaseOutcome::VerifiedUnlink,
                    "absence_after_intent" => AudioPayloadReleaseOutcome::AbsenceAfterIntent,
                    _ => return Err(inconsistent_journal()),
                };
                completed_through = Some(
                    completed_through.map_or(completed_at_ms, |t: i64| t.max(completed_at_ms)),
                );
                Some(AudioPayloadReleaseCompletion {
                    outcome,
                    completed_at_ms,
                })
            }
            _ => return Err(inconsistent_journal()),
        };
        releases.push(AudioPayloadReleaseEntry {
            ordinal: index as u32,
            parents: AudioReleaseParents {
                original: decode(&row.original_parent)?,
                staging: decode(&row.staging_parent)?,
            },
            intended_at_ms: row.intended_at_ms,
            completion,
        });
    }
    let terminal = if releases.len() == entries.len()
        && releases
            .last()
            .is_some_and(|entry| entry.completion.is_some())
    {
        completed_through
    } else {
        None
    };
    if released != terminal {
        return Err(inconsistent_journal());
    }
    Ok(releases)
}

#[async_trait::async_trait]
impl AudioPayloadReleaseStore for SqliteStore {
    async fn check_audio_release_approval(
        &self,
        unit: &mut Self::Unit,
        plan: &str,
    ) -> Result<bool, PersistenceError> {
        super::automatic_retention::check_grant(unit, plan, false).await
    }

    async fn begin_owned_audio_payload_release(
        &self,
        unit: &mut Self::Unit,
        approval: &ApprovedAudioRemoval,
        ordinal: u32,
        parents: AudioReleaseParents,
        at_ms: i64,
    ) -> Result<Option<i64>, PersistenceError> {
        let ordinal = i64::from(ordinal);
        let original = encode(&parents.original)?;
        let staging = encode(&parents.staging)?;
        sqlx::query_file_scalar!(
            "src/storage/begin_owned_audio_payload_release.sql",
            approval.plan_id,
            approval.reviewed_digest,
            ordinal,
            original,
            staging,
            at_ms
        )
        .fetch_optional(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)
    }

    async fn complete_owned_audio_payload_release(
        &self,
        unit: &mut Self::Unit,
        plan_id: &str,
        entry: &AudioPayloadReleaseEntry,
        outcome: AudioPayloadReleaseOutcome,
        at_ms: i64,
    ) -> Result<Option<i64>, PersistenceError> {
        let ordinal = i64::from(entry.ordinal);
        let outcome = match outcome {
            AudioPayloadReleaseOutcome::VerifiedUnlink => "verified_unlink",
            AudioPayloadReleaseOutcome::AbsenceAfterIntent => "absence_after_intent",
        };
        sqlx::query_file_scalar!(
            "src/storage/complete_owned_audio_payload_release.sql",
            plan_id,
            ordinal,
            entry.intended_at_ms,
            outcome,
            at_ms
        )
        .fetch_optional(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)
    }

    async fn finish_owned_audio_payload_release(
        &self,
        unit: &mut Self::Unit,
        approval: &ApprovedAudioRemoval,
    ) -> Result<Option<i64>, PersistenceError> {
        sqlx::query_file_scalar!(
            "src/storage/finish_owned_audio_payload_release.sql",
            approval.plan_id,
            approval.reviewed_digest
        )
        .fetch_optional(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)
    }
}

#[async_trait::async_trait]
impl parakeet_application::storage::content::audio_workflow::RecordingAudioOperations
    for SqliteStore
{
    async fn current_audio_operation(
        &self,
        recording_id: &str,
    ) -> Result<Option<String>, PersistenceError> {
        sqlx::query_file_scalar!(
            "src/storage/current_recording_audio_removal.sql",
            recording_id
        )
        .fetch_one(&self.pool)
        .await
        .map_err(PersistenceError::new)
    }
}
