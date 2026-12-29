//! Atomic locator settlement for an explicitly approved, fully staged operation.
use super::restoration::{
    check_dependencies, checked_unit, exact_approval, file_action, unsafe_track, valid_clock,
};
use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioLocatorSettlementReceipt {
    pub plan_id: String,
    pub recording_id: String,
    pub reviewed_digest: String,
    pub settled_at_ms: i64,
    pub track_count: usize,
}

#[async_trait]
pub trait AudioLocatorSettlementStore: AudioRemovalJournalStore + AudioRecoveryStore {
    /// The supplied unit owns the exact current recovery snapshot. This write
    /// must mark settlement and clear all reviewed locators in that same unit.
    async fn settle_owned_audio_locators(
        &self,
        unit: &mut Self::Unit,
        journal: &AudioRemovalJournal,
        at_ms: i64,
    ) -> Result<Option<i64>, PersistenceError>;
}

pub struct AudioLocatorSettlementService<S> {
    store: Arc<S>,
    inspection: AudioRecoveryService,
    ownership: Arc<dyn AudioRemovalLocking>,
}

impl<S: AudioLocatorSettlementStore + 'static> AudioLocatorSettlementService<S>
where
    S::Unit: 'static,
{
    pub fn new(store: Arc<S>, ownership: Arc<dyn AudioRemovalLocking>) -> Self {
        Self {
            inspection: AudioRecoveryService::new(store.clone(), ownership.clone()),
            store,
            ownership,
        }
    }

    pub async fn settle(
        &self,
        approval: ApprovedAudioRemoval,
        at_ms: i64,
    ) -> Result<AudioLocatorSettlementReceipt, RecoverOwnedAudioError> {
        valid_clock(at_ms)?;
        let journal = self.inspection.journal(&approval.plan_id).await?;
        exact_approval(&journal, &approval)?;
        if let Some(at_ms) = journal.settled_at_ms {
            // Historical receipt replay does not depend on the current names.
            if !self
                .store
                .matches_audio_removal_library(&journal.evidence.scope)
                .await?
            {
                return Err(RecoverOwnedAudioError::JournalConflict);
            }
            let locks = self
                .ownership
                .acquire_audio_removal(&journal.evidence.scope, &[])
                .await
                .map_err(InspectAudioRecoveryError::from)?;
            if locks.scope() != &journal.evidence.scope {
                return Err(RecoverOwnedAudioError::JournalConflict);
            }
            return Ok(receipt(&journal, at_ms));
        }
        let store = self.store.clone();
        let id = approval.plan_id.clone();
        self.inspection
            .with_inspection(&id, move |held| async move {
                apply(&*store, &held, &approval, at_ms).await
            })
            .await?
    }
}

async fn apply<S: AudioLocatorSettlementStore>(
    store: &S,
    held: &GuardedAudioRecovery,
    approval: &ApprovedAudioRemoval,
    at_ms: i64,
) -> Result<AudioLocatorSettlementReceipt, RecoverOwnedAudioError> {
    let report = held.report();
    let journal = &report.journal;
    exact_approval(journal, approval)?;
    if let Some(at_ms) = journal.settled_at_ms {
        return Ok(receipt(journal, at_ms));
    }
    if journal.restoring_at_ms.is_some() {
        return Err(RecoverOwnedAudioError::JournalConflict);
    }
    check_dependencies(report, true)?;
    let mut timestamps = Vec::with_capacity(journal.entries.len());
    for (entry, track) in journal.entries.iter().zip(&report.tracks) {
        if entry.state != AudioRecoveryState::Staged {
            return Err(RecoverOwnedAudioError::NotStaged {
                ordinal: entry.ordinal,
            });
        }
        match (&track.original, &track.staging) {
            (AudioRecoveryName::Missing, AudioRecoveryName::Verified { changed_ns }) => {
                timestamps.push(*changed_ns);
            }
            _ => return Err(unsafe_track(track)),
        }
    }

    // Hashing and reference discovery ran under the same guards before the
    // writer. SQLite generation and journal are checked again in this unit.
    // Last-moment name checks after SQL writes can still roll back the unit.
    let mut unit = checked_unit(store, report, journal).await?;
    let at_ms = store
        .settle_owned_audio_locators(&mut unit, journal, at_ms)
        .await?
        .ok_or(RecoverOwnedAudioError::JournalConflict)?;
    for (ordinal, stamp) in timestamps.into_iter().enumerate() {
        file_action(
            held,
            journal,
            ordinal,
            stamp,
            AudioRecoveryFileAction::VerifyStaging,
        )
        .await?;
    }
    unit.commit().await?;
    Ok(receipt(journal, at_ms))
}

fn receipt(journal: &AudioRemovalJournal, at_ms: i64) -> AudioLocatorSettlementReceipt {
    AudioLocatorSettlementReceipt {
        plan_id: journal.evidence.id.clone(),
        recording_id: journal.evidence.recording_id.clone(),
        reviewed_digest: journal.reviewed_digest.clone(),
        settled_at_ms: at_ms,
        track_count: journal.entries.len(),
    }
}
