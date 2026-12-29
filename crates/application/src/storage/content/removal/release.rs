//! Durable release intent and a guarded action boundary for an exact payload.
use super::restoration::{
    check_dependencies, checked_unit, exact_approval, unsafe_track, valid_clock,
};
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioReleaseParents {
    pub original: AudioPhysicalKey,
    pub staging: AudioPhysicalKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioReleaseStagingCheck {
    Present { changed_ns: i128 },
    Absent,
    SyncAbsent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioPayloadReleaseOutcome {
    VerifiedUnlink,
    AbsenceAfterIntent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPayloadReleaseCompletion {
    pub outcome: AudioPayloadReleaseOutcome,
    pub completed_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPayloadReleaseEntry {
    pub ordinal: u32,
    pub parents: AudioReleaseParents,
    pub intended_at_ms: i64,
    pub completion: Option<AudioPayloadReleaseCompletion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPayloadReleaseProgress {
    pub plan_id: String,
    pub reviewed_digest: String,
    pub track: AudioPayloadReleaseEntry,
    /// Present only when every track has a durable outcome.
    pub released_at_ms: Option<i64>,
}

#[derive(Debug)]
pub struct AudioPayloadReleaseBatchProgress {
    pub plan_id: String,
    pub reviewed_digest: String,
    /// Known committed entries, including a pending intent if one was recorded.
    pub tracks: Vec<AudioPayloadReleaseEntry>,
    pub released_at_ms: Option<i64>,
    /// A new invocation must obtain fresh proof before continuing.
    pub stopped: Option<AudioPayloadReleaseStop>,
}

#[derive(Debug)]
pub struct AudioPayloadReleaseStop {
    pub ordinal: u32,
    pub error: ReleaseOwnedAudioPayloadError,
}

#[async_trait]
pub trait AudioPayloadReleaseStore: AudioRemovalJournalStore + AudioRecoveryStore {
    async fn check_audio_release_approval(
        &self,
        _unit: &mut Self::Unit,
        _plan: &str,
    ) -> Result<bool, PersistenceError> {
        Ok(true)
    }

    async fn begin_owned_audio_payload_release(
        &self,
        unit: &mut Self::Unit,
        approval: &ApprovedAudioRemoval,
        ordinal: u32,
        parents: AudioReleaseParents,
        at_ms: i64,
    ) -> Result<Option<i64>, PersistenceError>;

    async fn complete_owned_audio_payload_release(
        &self,
        unit: &mut Self::Unit,
        plan_id: &str,
        entry: &AudioPayloadReleaseEntry,
        outcome: AudioPayloadReleaseOutcome,
        at_ms: i64,
    ) -> Result<Option<i64>, PersistenceError>;

    async fn finish_owned_audio_payload_release(
        &self,
        unit: &mut Self::Unit,
        approval: &ApprovedAudioRemoval,
    ) -> Result<Option<i64>, PersistenceError>;
}

/// Issued once per freshly guarded action. The borrowed scope has no ownership
/// outside the action and cannot be recovered from a persisted receipt.
pub struct AudioPayloadReleaseAccess<'a> {
    held: &'a GuardedAudioRecovery,
    intent: &'a AudioPayloadReleaseEntry,
    changed_ns: i128,
}

impl<'a> AudioPayloadReleaseAccess<'a> {
    pub fn evidence(&self) -> &AudioRemovalEvidence {
        &self.held.report().journal.evidence
    }

    pub fn track(&self) -> &ReviewedOwnedAudioTrack {
        &self.evidence().tracks[self.intent.ordinal as usize]
    }

    pub fn staged_entry(&self) -> &AudioRecoveryEntry {
        &self.held.report().journal.entries[self.intent.ordinal as usize]
    }

    pub fn intent(&self) -> &AudioPayloadReleaseEntry {
        self.intent
    }

    pub fn observed_changed_ns(&self) -> i128 {
        self.changed_ns
    }

    pub fn locks(&self) -> &'a dyn HeldAudioRemovalLocks {
        self.held.locks()
    }
}

/// Success attests that this action removed the exact staged name. The service
/// also checks and syncs absence before committing. An error leaves the intent
/// outstanding whether the name was changed or not.
#[async_trait]
pub trait AudioPayloadReleaseAction: Send + Sync {
    async fn release(&self, access: AudioPayloadReleaseAccess<'_>) -> Result<(), CapabilityError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ReleaseOwnedAudioPayloadError {
    #[error(transparent)]
    Recovery(#[from] RecoverOwnedAudioError),
    #[error(transparent)]
    Inspection(#[from] InspectAudioRecoveryError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Files(#[from] CapabilityError),
    #[error("the exact plan has no settled locator receipt")]
    NotSettled,
    #[error("release must use the next unresolved track in journal order")]
    OutOfOrder,
    #[error("release directory identity changed")]
    ChangedParents,
}

pub struct AudioPayloadReleaseService<S> {
    store: Arc<S>,
    inspection: AudioRecoveryService,
    ownership: Arc<dyn AudioRemovalLocking>,
}

impl<S: AudioPayloadReleaseStore + 'static> AudioPayloadReleaseService<S>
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

    pub async fn release_track(
        &self,
        approval: ApprovedAudioRemoval,
        ordinal: u32,
        at_ms: i64,
        action: Arc<dyn AudioPayloadReleaseAction>,
    ) -> Result<AudioPayloadReleaseProgress, ReleaseOwnedAudioPayloadError> {
        let journal = self.approved_journal(&approval, at_ms).await?;
        let index = ordinal as usize;
        if let Some(entry) = completed_track(&journal, index) {
            let latest = self.receipt_under_scope(&approval, &journal).await?;
            if completed_track(&latest, index) != Some(entry) {
                return Err(RecoverOwnedAudioError::JournalConflict.into());
            }
            return Ok(progress(&latest, entry.clone()));
        }
        let store = self.store.clone();
        let id = approval.plan_id.clone();
        self.inspection
            .with_inspection(&id, move |held| async move {
                let report = held.report();
                let mut journal = report.journal.clone();
                exact_approval(&journal, &approval)?;
                if let Some(entry) = completed_track(&journal, index) {
                    return Ok(progress(&journal, entry.clone()));
                }
                let next = release_start(report)?;
                if index != next {
                    return Err(ReleaseOwnedAudioPayloadError::OutOfOrder);
                }
                let staging = preflight(report, next)?[0];
                let entry = release_next(
                    &*store,
                    &held,
                    &approval,
                    &mut journal,
                    staging,
                    at_ms,
                    &*action,
                )
                .await?;
                Ok(progress(&journal, entry))
            })
            .await?
    }

    /// Release the remaining tracks using a single invocation-scoped
    /// inspection. Checks and commits still happen one track at a time.
    pub async fn release_all_remaining(
        &self,
        approval: ApprovedAudioRemoval,
        at_ms: i64,
        action: Arc<dyn AudioPayloadReleaseAction>,
    ) -> Result<AudioPayloadReleaseBatchProgress, ReleaseOwnedAudioPayloadError> {
        let journal = self.approved_journal(&approval, at_ms).await?;
        if journal.released_at_ms.is_some() {
            let latest = self.receipt_under_scope(&approval, &journal).await?;
            if latest != journal {
                return Err(RecoverOwnedAudioError::JournalConflict.into());
            }
            return Ok(batch_progress(latest, None));
        }
        let store = self.store.clone();
        let id = approval.plan_id.clone();
        self.inspection
            .with_inspection(&id, move |held| async move {
                let report = held.report();
                let mut journal = report.journal.clone();
                exact_approval(&journal, &approval)?;
                if journal.released_at_ms.is_some() {
                    return Ok(batch_progress(journal, None));
                }
                let next = release_start(report)?;
                for (index, staging) in preflight(report, next)?.into_iter().enumerate() {
                    if let Err(error) = release_next(
                        &*store,
                        &held,
                        &approval,
                        &mut journal,
                        staging,
                        at_ms,
                        &*action,
                    )
                    .await
                    {
                        let stopped = AudioPayloadReleaseStop {
                            ordinal: (next + index) as u32,
                            error,
                        };
                        return Ok(batch_progress(journal, Some(stopped)));
                    }
                }
                Ok(batch_progress(journal, None))
            })
            .await?
    }

    async fn approved_journal(
        &self,
        approval: &ApprovedAudioRemoval,
        at_ms: i64,
    ) -> Result<AudioRemovalJournal, ReleaseOwnedAudioPayloadError> {
        valid_clock(at_ms).map_err(RecoverOwnedAudioError::from)?;
        let journal = self.inspection.journal(&approval.plan_id).await?;
        exact_approval(&journal, approval)?;
        if journal.settled_at_ms.is_none() {
            return Err(ReleaseOwnedAudioPayloadError::NotSettled);
        }
        Ok(journal)
    }

    async fn receipt_under_scope(
        &self,
        approval: &ApprovedAudioRemoval,
        journal: &AudioRemovalJournal,
    ) -> Result<AudioRemovalJournal, ReleaseOwnedAudioPayloadError> {
        if !self
            .store
            .matches_audio_removal_library(&journal.evidence.scope)
            .await?
        {
            return Err(RecoverOwnedAudioError::JournalConflict.into());
        }
        let locks = self
            .ownership
            .acquire_audio_removal(&journal.evidence.scope, &[])
            .await
            .map_err(InspectAudioRecoveryError::from)?;
        if locks.scope() != &journal.evidence.scope {
            return Err(RecoverOwnedAudioError::JournalConflict.into());
        }
        let latest = self.inspection.journal(&approval.plan_id).await?;
        exact_approval(&latest, approval)?;
        Ok(latest)
    }
}

fn completed_track(
    journal: &AudioRemovalJournal,
    index: usize,
) -> Option<&AudioPayloadReleaseEntry> {
    journal
        .payload_releases
        .get(index)
        .filter(|entry| entry.completion.is_some())
}

fn next_track(journal: &AudioRemovalJournal) -> usize {
    journal
        .payload_releases
        .iter()
        .take_while(|entry| entry.completion.is_some())
        .count()
}

fn release_start(report: &AudioRecoveryReport) -> Result<usize, ReleaseOwnedAudioPayloadError> {
    let journal = &report.journal;
    if journal.settled_at_ms.is_none() {
        return Err(ReleaseOwnedAudioPayloadError::NotSettled);
    }
    if !report.dependencies.locators_cleared
        || journal.restoring_at_ms.is_some()
        || journal.released_at_ms.is_some()
    {
        return Err(RecoverOwnedAudioError::JournalConflict.into());
    }
    check_dependencies(report, true)?;
    let next = next_track(journal);
    if next >= journal.entries.len() {
        return Err(ReleaseOwnedAudioPayloadError::OutOfOrder);
    }
    Ok(next)
}

async fn release_next<S: AudioPayloadReleaseStore>(
    store: &S,
    held: &GuardedAudioRecovery,
    approval: &ApprovedAudioRemoval,
    journal: &mut AudioRemovalJournal,
    staging: AudioReleaseStagingCheck,
    at_ms: i64,
    action: &dyn AudioPayloadReleaseAction,
) -> Result<AudioPayloadReleaseEntry, ReleaseOwnedAudioPayloadError> {
    use AudioPayloadReleaseOutcome::*;
    use AudioReleaseStagingCheck::*;
    let report = held.report();
    let index = next_track(journal);
    let ordinal = journal.entries[index].ordinal;
    if journal.payload_releases.len() == index {
        let mut unit = checked_unit(store, report, journal).await?;
        verify_completed_prefix(held, journal, index).await?;
        let parents = held
            .locks()
            .verify_payload_release_names(journal, ordinal, staging)
            .await?;
        let intended = store
            .begin_owned_audio_payload_release(&mut unit, approval, ordinal, parents, at_ms)
            .await?
            .ok_or(RecoverOwnedAudioError::JournalConflict)?;
        unit.commit().await?;
        journal.payload_releases.push(AudioPayloadReleaseEntry {
            ordinal,
            parents,
            intended_at_ms: intended,
            completion: None,
        });
    }
    let intent = &journal.payload_releases[index];

    // A fresh writer checks both the evolving journal and the original
    // inspection generation before any action can use that proof.
    let mut unit = checked_unit(store, report, journal).await?;
    if !store
        .check_audio_release_approval(&mut unit, &approval.plan_id)
        .await?
    {
        return Err(RecoverOwnedAudioError::JournalConflict.into());
    }
    verify_completed_prefix(held, journal, index).await?;
    let parents = held
        .locks()
        .verify_payload_release_names(journal, ordinal, staging)
        .await?;
    if parents != intent.parents {
        return Err(ReleaseOwnedAudioPayloadError::ChangedParents);
    }
    let outcome = if let Present { changed_ns } = staging {
        action
            .release(AudioPayloadReleaseAccess {
                held,
                intent,
                changed_ns,
            })
            .await?;
        VerifiedUnlink
    } else {
        AbsenceAfterIntent
    };

    verify_absent(held, journal, intent, SyncAbsent).await?;
    let completed = store
        .complete_owned_audio_payload_release(&mut unit, &approval.plan_id, intent, outcome, at_ms)
        .await?
        .ok_or(RecoverOwnedAudioError::JournalConflict)?;
    let mut entry = intent.clone();
    entry.completion = Some(AudioPayloadReleaseCompletion {
        outcome,
        completed_at_ms: completed,
    });
    let released_at_ms = if index + 1 == journal.entries.len() {
        verify_completed_prefix(held, journal, index).await?;
        Some(
            store
                .finish_owned_audio_payload_release(&mut unit, approval)
                .await?
                .ok_or(RecoverOwnedAudioError::JournalConflict)?,
        )
    } else {
        None
    };
    unit.commit().await?;
    journal.payload_releases[index] = entry.clone();
    journal.released_at_ms = released_at_ms;
    Ok(entry)
}

fn preflight(
    report: &AudioRecoveryReport,
    selected: usize,
) -> Result<Vec<AudioReleaseStagingCheck>, ReleaseOwnedAudioPayloadError> {
    use AudioReleaseStagingCheck::*;
    let mut remaining = Vec::with_capacity(report.tracks.len() - selected);
    for (index, track) in report.tracks.iter().enumerate() {
        if index < selected {
            if track.location() != AudioRecoveryLocation::Missing {
                return Err(unsafe_track(track).into());
            }
            continue;
        }
        let staging = match (&track.original, &track.staging) {
            (AudioRecoveryName::Missing, AudioRecoveryName::Verified { changed_ns }) => Present {
                changed_ns: *changed_ns,
            },
            (AudioRecoveryName::Missing, AudioRecoveryName::Missing)
                if index == selected && report.journal.payload_releases.get(index).is_some() =>
            {
                Absent
            }
            _ => return Err(unsafe_track(track).into()),
        };
        remaining.push(staging);
    }
    Ok(remaining)
}

fn batch_progress(
    journal: AudioRemovalJournal,
    stopped: Option<AudioPayloadReleaseStop>,
) -> AudioPayloadReleaseBatchProgress {
    AudioPayloadReleaseBatchProgress {
        plan_id: journal.evidence.id,
        reviewed_digest: journal.reviewed_digest,
        tracks: journal.payload_releases,
        released_at_ms: journal.released_at_ms,
        stopped,
    }
}

async fn verify_completed_prefix(
    held: &GuardedAudioRecovery,
    journal: &AudioRemovalJournal,
    count: usize,
) -> Result<(), ReleaseOwnedAudioPayloadError> {
    for entry in &journal.payload_releases[..count] {
        verify_absent(held, journal, entry, AudioReleaseStagingCheck::Absent).await?;
    }
    Ok(())
}

async fn verify_absent(
    held: &GuardedAudioRecovery,
    journal: &AudioRemovalJournal,
    intent: &AudioPayloadReleaseEntry,
    staging: AudioReleaseStagingCheck,
) -> Result<(), ReleaseOwnedAudioPayloadError> {
    let parents = held
        .locks()
        .verify_payload_release_names(journal, intent.ordinal, staging)
        .await?;
    if parents != intent.parents {
        return Err(ReleaseOwnedAudioPayloadError::ChangedParents);
    }
    Ok(())
}

fn progress(
    journal: &AudioRemovalJournal,
    track: AudioPayloadReleaseEntry,
) -> AudioPayloadReleaseProgress {
    AudioPayloadReleaseProgress {
        plan_id: journal.evidence.id.clone(),
        reviewed_digest: journal.reviewed_digest.clone(),
        track,
        released_at_ms: journal.released_at_ms,
    }
}
