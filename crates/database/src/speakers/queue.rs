//! SQLite adapter for the durable speaker decision queue.
use super::*;
use jesinia_application::new_id;
use jesinia_application::speakers::{
    CancelSpeakerDecisionOutcome, CompleteSpeakerDecisionInput, CompleteSpeakerDecisionOutcome,
    EnqueueSpeakerDecision, EnqueueSpeakerDecisionOutcome, SavedRematchResult,
    SettleSpeakerDecisionInput, SettleSpeakerDecisionOutcome, SpeakerDecisionClaim,
    SpeakerDecisionClaimState, SpeakerDecisionEvidence, SpeakerDecisionKind,
    SpeakerDecisionOutcome, SpeakerDecisionPreflight, SpeakerDecisionQueueEntry,
    SpeakerDecisionQueueQueries, SpeakerDecisionQueueStatus, SpeakerDecisionQueueStore,
    SpeakerDecisionQueueWrites,
};
use serde::{Deserialize, Serialize};
use sqlx::SqliteConnection;
use std::collections::BTreeSet;

#[derive(Serialize, Deserialize)]
struct QueuePayload {
    decision: SpeakerDecisionKind,
    evidence: SpeakerDecisionEvidence,
    enqueued_at: String,
}

/// Normalize an RFC 3339 timestamp to fixed-width UTC nanoseconds so lexical
/// expiry checks agree with real time across offsets and fractional seconds.
fn canonical_time(value: &str) -> Result<String, PersistenceError> {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|time| {
            time.with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
        })
        .map_err(PersistenceError::new)
}

fn queue_status(value: &str) -> Result<SpeakerDecisionQueueStatus, PersistenceError> {
    match value {
        "queued" => Ok(SpeakerDecisionQueueStatus::Queued),
        "claimed" => Ok(SpeakerDecisionQueueStatus::Claimed),
        "settled" => Ok(SpeakerDecisionQueueStatus::Settled),
        "cancelled" => Ok(SpeakerDecisionQueueStatus::Cancelled),
        other => Err(PersistenceError::new(std::io::Error::other(format!(
            "unknown speaker decision queue status: {other}"
        )))),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_entry(
    id: String,
    recording_id: String,
    status: String,
    attempts: i64,
    claim_owner: Option<String>,
    claim_token: Option<String>,
    claimed_at: Option<String>,
    claim_expires_at: Option<String>,
    cancelled_at: Option<String>,
    settled_at: Option<String>,
    outcome: Option<String>,
    data: String,
) -> Result<SpeakerDecisionQueueEntry, PersistenceError> {
    let payload: QueuePayload = decode(&data)?;
    let status = queue_status(&status)?;
    let claim = match (claim_owner, claim_token, claimed_at, claim_expires_at) {
        (None, None, None, None) => None,
        (Some(owner), Some(token), Some(claimed_at), Some(expires_at))
            if status == SpeakerDecisionQueueStatus::Claimed =>
        {
            Some(SpeakerDecisionClaim {
                owner,
                token,
                claimed_at,
                expires_at,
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
        row.claim_expires_at,
        row.cancelled_at,
        row.settled_at,
        row.outcome,
        row.data,
    )
    .map(Some)
}

async fn rematch_candidate_matches(
    db: &mut SqliteConnection,
    entry: &SpeakerDecisionQueueEntry,
) -> Result<bool, PersistenceError> {
    let SpeakerDecisionKind::Suggestion { candidate, .. } = &entry.decision else {
        return Ok(true);
    };
    let row = sqlx::query_file!(
        "src/speakers/queue_rematch_candidate_state.sql",
        entry.recording_id,
        candidate.pass_id,
        candidate.segment_id
    )
    .fetch_one(&mut *db)
    .await
    .map_err(PersistenceError::new)?;
    if row.latest_pass_id.as_deref() != Some(candidate.pass_id.as_str())
        || row.proposed_profile_id.as_deref() != Some(candidate.proposed_profile_id.as_str())
    {
        return Ok(false);
    }
    let Some(data) = row.outcome_data else {
        return Ok(false);
    };
    let result: SavedRematchResult = decode(&data)?;
    Ok(matches!(
        &result,
        SavedRematchResult::Suggested { evidence, .. } if evidence == &candidate.evidence
    ))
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
    if !rematch_candidate_matches(db, entry).await? {
        return Ok(false);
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

async fn target_identities_current(
    db: &mut SqliteConnection,
    entry: &SpeakerDecisionQueueEntry,
) -> Result<bool, PersistenceError> {
    let targets = encode(&entry.evidence.targets)?;
    let rows = sqlx::query_file!(
        "src/speakers/queue_target_identity.sql",
        entry.recording_id,
        targets
    )
    .fetch_all(&mut *db)
    .await
    .map_err(PersistenceError::new)?;
    if rows.len() != entry.evidence.targets.len() {
        return Ok(false);
    }
    Ok(entry.evidence.targets.iter().all(|target| {
        rows.iter()
            .find(|row| row.segment_id == target.segment_id)
            .is_some_and(|row| row.is_current)
    }))
}

async fn load_target_history(
    db: &mut SqliteConnection,
    segment_id: &str,
) -> Result<Vec<Correction>, PersistenceError> {
    sqlx::query_file!("src/speakers/queue_target_history.sql", segment_id)
        .fetch_all(&mut *db)
        .await
        .map_err(PersistenceError::new)?
        .into_iter()
        .map(|row| {
            let mut correction: Correction = decode(&row.data)?;
            correction.profile_id = row.profile_id;
            Ok(correction)
        })
        .collect()
}

fn expected_correction(decision: &SpeakerDecisionKind) -> Option<(&'static str, Option<&str>)> {
    match decision {
        SpeakerDecisionKind::Individual { profile_id, .. } => match profile_id.as_deref() {
            Some(profile) if !profile.is_empty() => Some(("assign", Some(profile))),
            None => Some(("unknown", None)),
            Some(_) => None,
        },
        SpeakerDecisionKind::SelectedGroup { profile_id, .. } if !profile_id.is_empty() => {
            Some(("assign", Some(profile_id)))
        }
        SpeakerDecisionKind::SelectedGroup { .. } => None,
        SpeakerDecisionKind::Suggestion {
            candidate,
            action,
            replacement_profile_id,
        } => match action {
            jesinia_application::speakers::SuggestionQueueAction::Accept => {
                Some(("assign", Some(candidate.proposed_profile_id.as_str())))
            }
            jesinia_application::speakers::SuggestionQueueAction::Replace => replacement_profile_id
                .as_deref()
                .filter(|profile| !profile.is_empty())
                .map(|profile| ("assign", Some(profile))),
            jesinia_application::speakers::SuggestionQueueAction::Reject => Some(("reject", None)),
        },
    }
}

enum CorrectionProof {
    Owned(Vec<String>),
    StaleTarget,
    UnlinkedResult,
}

async fn verify_completion_corrections(
    db: &mut SqliteConnection,
    entry: &SpeakerDecisionQueueEntry,
    correction_ids: &[String],
) -> Result<CorrectionProof, PersistenceError> {
    if !target_identities_current(db, entry).await? || !rematch_candidate_matches(db, entry).await?
    {
        return Ok(CorrectionProof::StaleTarget);
    }
    let mut supplied = BTreeSet::new();
    for id in correction_ids {
        if id.trim().is_empty() || !supplied.insert(id.as_str()) {
            return Ok(CorrectionProof::UnlinkedResult);
        }
    }
    if supplied.len() != entry.evidence.targets.len() {
        return Ok(CorrectionProof::UnlinkedResult);
    }
    let Some((action, expected_profile)) = expected_correction(&entry.decision) else {
        return Ok(CorrectionProof::UnlinkedResult);
    };
    let mut actual = Vec::with_capacity(entry.evidence.targets.len());
    for target in &entry.evidence.targets {
        let history = load_target_history(db, &target.segment_id).await?;
        let prior_count = usize::try_from(target.correction_count).map_err(|_| {
            PersistenceError::new(std::io::Error::other("negative target correction count"))
        })?;
        if history.len() < prior_count {
            return Ok(CorrectionProof::StaleTarget);
        }
        if prior_count > 0
            && target.correction_id.as_deref() != Some(history[prior_count - 1].id.as_str())
        {
            return Ok(CorrectionProof::StaleTarget);
        }
        if let Some(decision_id) = &target.decision_id {
            let matches = history[..prior_count]
                .iter()
                .find(|correction| &correction.id == decision_id)
                .is_some_and(|correction| correction.profile_id == target.decision_profile_id);
            if !matches {
                return Ok(CorrectionProof::StaleTarget);
            }
        } else if target.decision_profile_id.is_some() {
            return Ok(CorrectionProof::StaleTarget);
        }
        if history.len() == prior_count {
            return Ok(CorrectionProof::UnlinkedResult);
        }
        if history.len() != prior_count + 1 {
            return Ok(CorrectionProof::StaleTarget);
        }
        let new = &history[prior_count];
        if new.action != action
            || new.profile_id.as_deref() != expected_profile
            || !supplied.contains(new.id.as_str())
        {
            return Ok(CorrectionProof::UnlinkedResult);
        }
        actual.push(new.id.clone());
    }
    Ok(CorrectionProof::Owned(actual))
}

enum CurrentClaim {
    Ready(Box<SpeakerDecisionQueueEntry>),
    ClaimLost,
    Cancelled,
    AlreadySettled,
    NotFound,
}

fn require_claim(entry: Option<SpeakerDecisionQueueEntry>, claim_token: &str) -> CurrentClaim {
    let Some(entry) = entry else {
        return CurrentClaim::NotFound;
    };
    match entry.status {
        SpeakerDecisionQueueStatus::Cancelled => CurrentClaim::Cancelled,
        SpeakerDecisionQueueStatus::Settled => CurrentClaim::AlreadySettled,
        SpeakerDecisionQueueStatus::Queued => CurrentClaim::ClaimLost,
        SpeakerDecisionQueueStatus::Claimed => {
            if entry
                .claim
                .as_ref()
                .is_some_and(|claim| claim.token == claim_token)
            {
                CurrentClaim::Ready(Box::new(entry))
            } else {
                CurrentClaim::ClaimLost
            }
        }
    }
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
                    row.claim_expires_at,
                    row.cancelled_at,
                    row.settled_at,
                    row.outcome,
                    row.data,
                )
            })
            .collect()
    }

    async fn speaker_decision_claim_state(
        &self,
        id: &str,
    ) -> Result<Option<SpeakerDecisionClaimState>, PersistenceError> {
        let row = sqlx::query_file!("src/speakers/queue_claim_state.sql", id)
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        row.map(|row| {
            Ok(SpeakerDecisionClaimState {
                status: queue_status(&row.status)?,
                claim_token: row.claim_token,
            })
        })
        .transpose()
    }

    async fn speaker_decision_next_claim_expiry(&self) -> Result<Option<String>, PersistenceError> {
        let row = sqlx::query_file!("src/speakers/queue_next_claim_expiry.sql")
            .fetch_one(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        Ok(row.expires_at)
    }

    async fn speaker_decision_queue_has_pending(&self) -> Result<bool, PersistenceError> {
        sqlx::query_file_scalar!("src/speakers/queue_has_pending.sql")
            .fetch_one(&self.pool)
            .await
            .map_err(PersistenceError::new)
    }
}

#[async_trait]
impl SpeakerDecisionQueueWrites for SqliteStore {
    async fn enqueue_speaker_decision(
        &self,
        item: &EnqueueSpeakerDecision,
    ) -> Result<EnqueueSpeakerDecisionOutcome, PersistenceError> {
        item.validate().map_err(PersistenceError::new)?;
        let dedupe_key = item.dedupe_key().map_err(PersistenceError::new)?;
        let kind = item.decision.kind_label();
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
                row.claim_expires_at,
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
            enqueued_at: canonical_time(&item.enqueued_at)?,
        };
        let data = encode(&payload)?;
        sqlx::query_file!(
            "src/speakers/queue_insert.sql",
            item.id,
            item.recording_id,
            dedupe_key,
            kind,
            data
        )
        .execute(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
        let inserted = load_entry(&mut tx, &item.id).await?.ok_or_else(|| {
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
        expires_at: &str,
    ) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError> {
        let token = new_id();
        let claimed_at = canonical_time(claimed_at)?;
        let expires_at = canonical_time(expires_at)?;
        if expires_at <= claimed_at {
            return Err(PersistenceError::new(std::io::Error::other(
                "speaker decision claim expiry must be after its claim time",
            )));
        }
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let row = sqlx::query_file!(
            "src/speakers/queue_claim_next.sql",
            owner,
            token,
            claimed_at,
            expires_at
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
                    row.claim_expires_at,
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

    async fn recover_claimed_speaker_decisions(
        &self,
        now: &str,
    ) -> Result<usize, PersistenceError> {
        let now = canonical_time(now)?;
        let count = sqlx::query_file!("src/speakers/queue_recover_claimed.sql", now)
            .execute(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .rows_affected();
        usize::try_from(count).map_err(PersistenceError::new)
    }

    async fn renew_speaker_decision_claim(
        &self,
        id: &str,
        claim_token: &str,
        expires_at: &str,
    ) -> Result<bool, PersistenceError> {
        let expires_at = canonical_time(expires_at)?;
        let changed = sqlx::query_file!(
            "src/speakers/queue_renew_claim.sql",
            id,
            claim_token,
            expires_at
        )
        .execute(&self.pool)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected();
        Ok(changed == 1)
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
        let Some(entry) = load_entry(&mut tx, id).await? else {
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
        let cancelled_at = canonical_time(cancelled_at)?;
        let changed = sqlx::query_file!("src/speakers/queue_cancel.sql", id, cancelled_at)
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?
            .rows_affected();
        if changed != 1 {
            tx.rollback().await.map_err(PersistenceError::new)?;
            return Ok(CancelSpeakerDecisionOutcome::NotFound);
        }
        let updated = load_entry(&mut tx, id).await?.ok_or_else(|| {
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
        match require_claim(
            load_entry(&mut tx, &settlement.id).await?,
            &settlement.claim_token,
        ) {
            CurrentClaim::Ready(_) => {}
            CurrentClaim::NotFound => {
                tx.rollback().await.map_err(PersistenceError::new)?;
                return Ok(SettleSpeakerDecisionOutcome::NotFound);
            }
            CurrentClaim::ClaimLost => {
                tx.rollback().await.map_err(PersistenceError::new)?;
                return Ok(SettleSpeakerDecisionOutcome::ClaimLost);
            }
            CurrentClaim::Cancelled => {
                tx.rollback().await.map_err(PersistenceError::new)?;
                return Ok(SettleSpeakerDecisionOutcome::Cancelled);
            }
            CurrentClaim::AlreadySettled => {
                tx.rollback().await.map_err(PersistenceError::new)?;
                return Ok(SettleSpeakerDecisionOutcome::AlreadySettled);
            }
        }
        let settled_at = canonical_time(&settlement.settled_at)?;
        let outcome: SpeakerDecisionOutcome = settlement.outcome.clone().into();
        let outcome_json = encode(&outcome)?;
        let changed = sqlx::query_file!(
            "src/speakers/queue_settle.sql",
            settlement.id,
            settlement.claim_token,
            settled_at,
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
        let updated = load_entry(&mut tx, &settlement.id).await?.ok_or_else(|| {
            PersistenceError::new(std::io::Error::other("settled speaker decision is missing"))
        })?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(SettleSpeakerDecisionOutcome::Settled(Box::new(updated)))
    }
}

#[async_trait]
impl SpeakerDecisionQueueStore<SqliteEnrollmentUnit> for SqliteStore {
    async fn held_speaker_decision_entry(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        id: &str,
    ) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError> {
        load_entry(&mut unit.transaction, id).await
    }

    async fn preflight_speaker_decision(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        id: &str,
        claim_token: &str,
    ) -> Result<SpeakerDecisionPreflight, PersistenceError> {
        match require_claim(load_entry(&mut unit.transaction, id).await?, claim_token) {
            CurrentClaim::NotFound => Ok(SpeakerDecisionPreflight::NotFound),
            CurrentClaim::ClaimLost => Ok(SpeakerDecisionPreflight::ClaimLost),
            CurrentClaim::Cancelled => Ok(SpeakerDecisionPreflight::Cancelled),
            CurrentClaim::AlreadySettled => Ok(SpeakerDecisionPreflight::AlreadySettled),
            CurrentClaim::Ready(entry) => {
                if !target_is_current(&mut unit.transaction, &entry).await? {
                    return Ok(SpeakerDecisionPreflight::StaleTarget);
                }
                Ok(SpeakerDecisionPreflight::Ready(entry))
            }
        }
    }

    async fn complete_speaker_decision(
        &self,
        unit: &mut SqliteEnrollmentUnit,
        completion: &CompleteSpeakerDecisionInput,
    ) -> Result<CompleteSpeakerDecisionOutcome, PersistenceError> {
        let entry = match require_claim(
            load_entry(&mut unit.transaction, &completion.id).await?,
            &completion.claim_token,
        ) {
            CurrentClaim::NotFound => return Ok(CompleteSpeakerDecisionOutcome::NotFound),
            CurrentClaim::ClaimLost => return Ok(CompleteSpeakerDecisionOutcome::ClaimLost),
            CurrentClaim::Cancelled => return Ok(CompleteSpeakerDecisionOutcome::Cancelled),
            CurrentClaim::AlreadySettled => {
                return Ok(CompleteSpeakerDecisionOutcome::AlreadySettled);
            }
            CurrentClaim::Ready(entry) => *entry,
        };
        let correction_ids = match verify_completion_corrections(
            &mut unit.transaction,
            &entry,
            &completion.correction_ids,
        )
        .await?
        {
            CorrectionProof::Owned(ids) => ids,
            CorrectionProof::StaleTarget => {
                return Ok(CompleteSpeakerDecisionOutcome::StaleTarget);
            }
            CorrectionProof::UnlinkedResult => {
                return Ok(CompleteSpeakerDecisionOutcome::UnlinkedResult);
            }
        };
        let settled_at = canonical_time(&completion.settled_at)?;
        let outcome = SpeakerDecisionOutcome::Applied { correction_ids };
        let outcome_json = encode(&outcome)?;
        let changed = sqlx::query_file!(
            "src/speakers/queue_settle.sql",
            completion.id,
            completion.claim_token,
            settled_at,
            outcome_json
        )
        .execute(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected();
        if changed != 1 {
            return Ok(CompleteSpeakerDecisionOutcome::ClaimLost);
        }
        let updated = load_entry(&mut unit.transaction, &completion.id)
            .await?
            .ok_or_else(|| {
                PersistenceError::new(std::io::Error::other("settled speaker decision is missing"))
            })?;
        Ok(CompleteSpeakerDecisionOutcome::Settled(Box::new(updated)))
    }
}
