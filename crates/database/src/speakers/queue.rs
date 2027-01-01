//! SQLite adapter for the durable speaker decision queue.
use super::*;
use jesinia_application::new_id;
use jesinia_application::speakers::{
    CancelSpeakerDecisionOutcome, EnqueueSpeakerDecision, EnqueueSpeakerDecisionOutcome,
    SettleSpeakerDecisionInput, SettleSpeakerDecisionOutcome, SpeakerDecisionClaim,
    SpeakerDecisionEvidence, SpeakerDecisionKind, SpeakerDecisionOutcome,
    SpeakerDecisionQueueEntry, SpeakerDecisionQueueQueries, SpeakerDecisionQueueStatus,
    SpeakerDecisionQueueWrites,
};
use serde::{Deserialize, Serialize};
use sqlx::SqliteConnection;

#[derive(Serialize, Deserialize)]
struct QueuePayload {
    decision: SpeakerDecisionKind,
    evidence: SpeakerDecisionEvidence,
    enqueued_at: String,
}

fn build_entry(
    id: String,
    recording_id: String,
    status: String,
    attempts: i64,
    claim_owner: Option<String>,
    claim_token: Option<String>,
    claimed_at: Option<String>,
    cancelled_at: Option<String>,
    settled_at: Option<String>,
    outcome: Option<String>,
    data: String,
) -> Result<SpeakerDecisionQueueEntry, PersistenceError> {
    let payload: QueuePayload = decode(&data)?;
    let status = match status.as_str() {
        "queued" => SpeakerDecisionQueueStatus::Queued,
        "claimed" => SpeakerDecisionQueueStatus::Claimed,
        "settled" => SpeakerDecisionQueueStatus::Settled,
        "cancelled" => SpeakerDecisionQueueStatus::Cancelled,
        other => {
            return Err(PersistenceError::new(std::io::Error::other(format!(
                "unknown speaker decision queue status: {other}"
            ))));
        }
    };
    let claim = match (claim_owner, claim_token, claimed_at) {
        (None, None, None) => None,
        (Some(owner), Some(token), Some(claimed_at))
            if status == SpeakerDecisionQueueStatus::Claimed =>
        {
            Some(SpeakerDecisionClaim {
                owner,
                token,
                claimed_at,
            })
        }
        _ => {
            return Err(PersistenceError::new(std::io::Error::other(
                "speaker decision queue claim is inconsistent",
            )));
        }
    };
    let outcome = outcome.map(|value| decode(&value)).transpose()?;
    let attempts = u64::try_from(attempts).map_err(PersistenceError::new)?;
    Ok(SpeakerDecisionQueueEntry {
        id,
        recording_id,
        decision: payload.decision,
        evidence: payload.evidence,
        enqueued_at: payload.enqueued_at,
        status,
        attempts,
        claim,
        cancelled_at,
        settled_at,
        outcome,
    })
}

async fn load_entry(
    db: &mut SqliteConnection,
    id: &str,
) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError> {
    let Some(row) = sqlx::query_file!("src/speakers/queue_by_id.sql", id)
        .fetch_optional(&mut *db)
        .await
        .map_err(PersistenceError::new)?
    else {
        return Ok(None);
    };
    build_entry(
        row.id,
        row.recording_id,
        row.status,
        row.attempts,
        row.claim_owner,
        row.claim_token,
        row.claimed_at,
        row.cancelled_at,
        row.settled_at,
        row.outcome,
        row.data,
    )
    .map(Some)
}

async fn target_is_current(
    db: &mut SqliteConnection,
    entry: &SpeakerDecisionQueueEntry,
) -> Result<bool, PersistenceError> {
    if !entry.evidence.targets.is_empty() {
        let targets = encode(&entry.evidence.targets)?;
        let rows = sqlx::query_file!(
            "src/speakers/queue_target_state.sql",
            entry.recording_id,
            targets
        )
        .fetch_all(&mut *db)
        .await
        .map_err(PersistenceError::new)?;
        if rows.len() != entry.evidence.targets.len() {
            return Ok(false);
        }
        for target in &entry.evidence.targets {
            let Some(row) = rows.iter().find(|row| row.segment_id == target.segment_id) else {
                return Ok(false);
            };
            if !row.is_current
                || row.correction_count != target.correction_count
                || row.correction_id != target.correction_id
                || !row.decision_matches
            {
                return Ok(false);
            }
        }
    }
    if let SpeakerDecisionKind::Suggestion { suggestion_id, .. } = &entry.decision {
        let Some(expected) = entry.evidence.suggestion_resolution_count else {
            return Ok(false);
        };
        let row = sqlx::query_file!(
            "src/speakers/queue_suggestion_state.sql",
            suggestion_id,
            entry.recording_id
        )
        .fetch_one(&mut *db)
        .await
        .map_err(PersistenceError::new)?;
        if !row.present || row.resolutions != expected {
            return Ok(false);
        }
    }
    if let Some(profile_id) = entry.decision.target_profile_id() {
        let present = sqlx::query_file_scalar!("src/speakers/queue_profile_exists.sql", profile_id)
            .fetch_one(&mut *db)
            .await
            .map_err(PersistenceError::new)?;
        if !present {
            return Ok(false);
        }
    }
    Ok(true)
}

#[async_trait]
impl SpeakerDecisionQueueQueries for SqliteStore {
    async fn speaker_decision_entry(
        &self,
        id: &str,
    ) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        load_entry(&mut db, id).await
    }

    async fn speaker_decision_queue(
        &self,
        recording_id: &str,
    ) -> Result<Vec<SpeakerDecisionQueueEntry>, PersistenceError> {
        let rows = sqlx::query_file!("src/speakers/queue_by_recording.sql", recording_id)
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        rows.into_iter()
            .map(|row| {
                build_entry(
                    row.id,
                    row.recording_id,
                    row.status,
                    row.attempts,
                    row.claim_owner,
                    row.claim_token,
                    row.claimed_at,
                    row.cancelled_at,
                    row.settled_at,
                    row.outcome,
                    row.data,
                )
            })
            .collect()
    }
}

#[async_trait]
impl SpeakerDecisionQueueWrites for SqliteStore {
    async fn enqueue_speaker_decision(
        &self,
        item: &EnqueueSpeakerDecision,
    ) -> Result<EnqueueSpeakerDecisionOutcome, PersistenceError> {
        let dedupe_key = item.dedupe_key().map_err(PersistenceError::new)?;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let existing = sqlx::query_file!(
            "src/speakers/queue_by_dedupe.sql",
            item.recording_id,
            dedupe_key
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
        if let Some(row) = existing {
            let entry = build_entry(
                row.id,
                row.recording_id,
                row.status,
                row.attempts,
                row.claim_owner,
                row.claim_token,
                row.claimed_at,
                row.cancelled_at,
                row.settled_at,
                row.outcome,
                row.data,
            )?;
            tx.commit().await.map_err(PersistenceError::new)?;
            return Ok(EnqueueSpeakerDecisionOutcome::Duplicate(entry));
        }
        let payload = QueuePayload {
            decision: item.decision.clone(),
            evidence: item.evidence.clone(),
            enqueued_at: item.enqueued_at.clone(),
        };
        let data = encode(&payload)?;
        sqlx::query_file!(
            "src/speakers/queue_insert.sql",
            item.id,
            item.recording_id,
            dedupe_key,
            item.decision.kind_label(),
            data
        )
        .execute(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
        let inserted = load_entry(&mut *tx, &item.id).await?.ok_or_else(|| {
            PersistenceError::new(std::io::Error::other(
                "queued speaker decision is missing after insert",
            ))
        })?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(EnqueueSpeakerDecisionOutcome::Enqueued(inserted))
    }

    async fn claim_next_speaker_decision(
        &self,
        owner: &str,
        claimed_at: &str,
    ) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError> {
        let token = new_id();
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let row = sqlx::query_file!(
            "src/speakers/queue_claim_next.sql",
            owner,
            token,
            claimed_at
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
        let entry = row
            .map(|row| {
                build_entry(
                    row.id,
                    row.recording_id,
                    row.status,
                    row.attempts,
                    row.claim_owner,
                    row.claim_token,
                    row.claimed_at,
                    row.cancelled_at,
                    row.settled_at,
                    row.outcome,
                    row.data,
                )
            })
            .transpose()?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(entry)
    }

    async fn recover_claimed_speaker_decisions(&self) -> Result<usize, PersistenceError> {
        let count = sqlx::query_file!("src/speakers/queue_recover_claimed.sql")
            .execute(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .rows_affected();
        usize::try_from(count).map_err(PersistenceError::new)
    }

    async fn cancel_speaker_decision(
        &self,
        id: &str,
        cancelled_at: &str,
    ) -> Result<CancelSpeakerDecisionOutcome, PersistenceError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let Some(entry) = load_entry(&mut *tx, id).await? else {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(CancelSpeakerDecisionOutcome::NotFound);
        };
        match entry.status {
            SpeakerDecisionQueueStatus::Cancelled => {
                tx.rollback().await.map_err(PersistenceError::new)?;
                return Ok(CancelSpeakerDecisionOutcome::AlreadyCancelled(entry));
            }
            SpeakerDecisionQueueStatus::Settled => {
                tx.rollback().await.map_err(PersistenceError::new)?;
                return Ok(CancelSpeakerDecisionOutcome::AlreadySettled(entry));
            }
            SpeakerDecisionQueueStatus::Queued | SpeakerDecisionQueueStatus::Claimed => {}
        }
        let changed = sqlx::query_file!("src/speakers/queue_cancel.sql", id, cancelled_at)
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?
            .rows_affected();
        if changed != 1 {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(CancelSpeakerDecisionOutcome::NotFound);
        }
        let updated = load_entry(&mut *tx, id).await?.ok_or_else(|| {
            PersistenceError::new(std::io::Error::other(
                "cancelled speaker decision is missing",
            ))
        })?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(CancelSpeakerDecisionOutcome::Cancelled(updated))
    }

    async fn settle_speaker_decision(
        &self,
        settlement: &SettleSpeakerDecisionInput,
    ) -> Result<SettleSpeakerDecisionOutcome, PersistenceError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let Some(entry) = load_entry(&mut *tx, &settlement.id).await? else {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(SettleSpeakerDecisionOutcome::NotFound);
        };
        match entry.status {
            SpeakerDecisionQueueStatus::Cancelled => {
                tx.rollback().await.map_err(PersistenceError::new)?;
                return Ok(SettleSpeakerDecisionOutcome::Cancelled);
            }
            SpeakerDecisionQueueStatus::Settled => {
                tx.rollback().await.map_err(PersistenceError::new)?;
                return Ok(SettleSpeakerDecisionOutcome::AlreadySettled);
            }
            SpeakerDecisionQueueStatus::Queued => {
                tx.rollback().await.map_err(PersistenceError::new)?;
                return Ok(SettleSpeakerDecisionOutcome::ClaimLost);
            }
            SpeakerDecisionQueueStatus::Claimed => {}
        }
        let Some(claim) = entry.claim.as_ref() else {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(SettleSpeakerDecisionOutcome::ClaimLost);
        };
        if claim.token != settlement.claim_token {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(SettleSpeakerDecisionOutcome::ClaimLost);
        }
        let mut outcome = settlement.outcome.clone();
        let mut stale = false;
        if outcome.requires_fresh_target() && !target_is_current(&mut *tx, &entry).await? {
            stale = true;
            outcome = SpeakerDecisionOutcome::Conflict {
                reason: "The reviewed turn or speaker decision changed before completion.".into(),
            };
        }
        let outcome_json = encode(&outcome)?;
        let changed = sqlx::query_file!(
            "src/speakers/queue_settle.sql",
            settlement.id,
            settlement.claim_token,
            settlement.settled_at,
            outcome_json
        )
        .execute(&mut *tx)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected();
        if changed != 1 {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(SettleSpeakerDecisionOutcome::ClaimLost);
        }
        let updated = load_entry(&mut *tx, &settlement.id).await?.ok_or_else(|| {
            PersistenceError::new(std::io::Error::other("settled speaker decision is missing"))
        })?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(if stale {
            SettleSpeakerDecisionOutcome::StaleTarget(updated)
        } else {
            SettleSpeakerDecisionOutcome::Settled(updated)
        })
    }
}
