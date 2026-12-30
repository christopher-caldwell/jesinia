//! Explicit recovery actions under the read-only inspection's ownership.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioRecoveryFileAction {
    SyncOriginal,
    RestoreStaging,
    SyncStaging,
    VerifyOriginal,
    VerifyStaging,
}

/// A checked single-name action issued only inside a recovery writer unit.
pub struct AudioRecoveryFileTarget<'a> {
    journal: &'a AudioRemovalJournal,
    ordinal: usize,
    changed_ns: i128,
    action: AudioRecoveryFileAction,
}

impl AudioRecoveryFileTarget<'_> {
    pub fn journal(&self) -> &AudioRemovalJournal {
        self.journal
    }
    pub fn ordinal(&self) -> usize {
        self.ordinal
    }
    pub fn changed_ns(&self) -> i128 {
        self.changed_ns
    }
    pub fn action(&self) -> AudioRecoveryFileAction {
        self.action
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRestorationReceipt {
    pub plan_id: String,
    pub reviewed_digest: String,
    pub restored_at_ms: i64,
}

#[async_trait]
pub trait AudioRestorationStore: AudioRemovalJournalStore + AudioRecoveryStore {
    async fn begin_audio_restoration(
        &self,
        unit: &mut Self::Unit,
        journal: &AudioRemovalJournal,
        at_ms: i64,
    ) -> Result<bool, PersistenceError>;

    async fn finish_audio_restoration(
        &self,
        unit: &mut Self::Unit,
        journal: &AudioRemovalJournal,
        at_ms: i64,
    ) -> Result<Option<i64>, PersistenceError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RecoverOwnedAudioError {
    #[error(transparent)]
    Inspection(#[from] InspectAudioRecoveryError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Files(#[from] CapabilityError),
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error("the exact approved plan, digest, scope or journal no longer matches")]
    JournalConflict,
    #[error("audio locators have already been settled")]
    AlreadySettled,
    #[error("track {ordinal} has no durable staged receipt")]
    NotStaged { ordinal: u32 },
    #[error("scoped dependencies prevent this recovery action")]
    DependenciesChanged,
    #[error("the inspected database generation changed; inspect again")]
    StaleInspection,
    #[error("track {ordinal} has incompatible recovery evidence ({location:?})")]
    UnsafeTrack {
        ordinal: u32,
        location: AudioRecoveryLocation,
    },
}

pub struct AudioRestorationService<S> {
    store: Arc<S>,
    inspection: AudioRecoveryService,
    ownership: Arc<dyn AudioRemovalLocking>,
}

impl<S: AudioRestorationStore + 'static> AudioRestorationService<S>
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

    pub async fn restore(
        &self,
        approval: ApprovedAudioRemoval,
        at_ms: i64,
    ) -> Result<AudioRestorationReceipt, RecoverOwnedAudioError> {
        valid_clock(at_ms)?;
        // Return a historical receipt even if subsequent operations changed
        // the live recording. The selected library and native root still matter.
        if let Some(receipt) = self.completed(&approval).await? {
            return Ok(receipt);
        }
        let store = self.store.clone();
        let id = approval.plan_id.clone();
        let replay = approval.clone();
        let result = self
            .inspection
            .with_inspection(&id, move |held| async move {
                restore(&*store, &held, &approval, at_ms).await
            })
            .await;
        match result {
            Err(InspectAudioRecoveryError::JournalConflict) => self
                .completed(&replay)
                .await?
                .ok_or(RecoverOwnedAudioError::JournalConflict),
            other => other?,
        }
    }

    async fn completed(
        &self,
        approval: &ApprovedAudioRemoval,
    ) -> Result<Option<AudioRestorationReceipt>, RecoverOwnedAudioError> {
        let journal = self.inspection.journal(&approval.plan_id).await?;
        exact_approval(&journal, approval)?;
        let Some(at_ms) = journal.restored_at_ms else {
            return Ok(None);
        };
        if !self
            .store
            .matches_audio_removal_library(&journal.evidence.scope)
            .await?
        {
            return Err(RecoverOwnedAudioError::JournalConflict);
        }
        let guard = self
            .ownership
            .acquire_audio_removal(&journal.evidence.scope, &[])
            .await
            .map_err(InspectAudioRecoveryError::from)?;
        if guard.scope() != &journal.evidence.scope {
            return Err(RecoverOwnedAudioError::JournalConflict);
        }
        Ok(Some(restored(&journal, at_ms)))
    }

    /// Certifies observed transfers for a later settlement action. An
    /// interrupted original-only entry is left for explicit restoration.
    pub async fn reconcile_staged(
        &self,
        approval: ApprovedAudioRemoval,
        at_ms: i64,
    ) -> Result<AudioRemovalJournal, RecoverOwnedAudioError> {
        valid_clock(at_ms)?;
        let store = self.store.clone();
        let id = approval.plan_id.clone();
        self.inspection
            .with_inspection(&id, move |held| async move {
                reconcile(&*store, &held, &approval, at_ms).await
            })
            .await?
    }
}

async fn restore<S: AudioRestorationStore>(
    store: &S,
    held: &GuardedAudioRecovery,
    approval: &ApprovedAudioRemoval,
    at_ms: i64,
) -> Result<AudioRestorationReceipt, RecoverOwnedAudioError> {
    use AudioRecoveryFileAction::*;
    use AudioRecoveryLocation::*;
    let report = held.report();
    let mut journal = report.journal.clone();
    exact_approval(&journal, approval)?;
    if journal.settled_at_ms.is_some() {
        return Err(RecoverOwnedAudioError::AlreadySettled);
    }
    check_dependencies(report, false)?;
    for seen in &report.tracks {
        if !matches!(seen.location(), OriginalOnly | StagingOnly) {
            return Err(unsafe_track(seen));
        }
    }
    if journal.restoring_at_ms.is_none() {
        let mut unit = checked_unit(store, report, &journal).await?;
        if !store
            .begin_audio_restoration(&mut unit, &journal, at_ms)
            .await?
        {
            return Err(RecoverOwnedAudioError::JournalConflict);
        }
        unit.commit().await?;
        journal.restoring_at_ms = Some(at_ms);
    }
    let mut stamps = Vec::with_capacity(report.tracks.len());
    for seen in &report.tracks {
        let (action, stamp) = match (&seen.original, &seen.staging) {
            (AudioRecoveryName::Verified { changed_ns }, _) => (SyncOriginal, *changed_ns),
            (_, AudioRecoveryName::Verified { changed_ns }) => (RestoreStaging, *changed_ns),
            _ => return Err(unsafe_track(seen)),
        };
        let unit = checked_unit(store, report, &journal).await?;
        stamps.push(file_action(held, &journal, seen.ordinal as usize, stamp, action).await?);
        unit.commit().await?;
    }

    let mut unit = checked_unit(store, report, &journal).await?;
    for (ordinal, stamp) in stamps.into_iter().enumerate() {
        file_action(held, &journal, ordinal, stamp, VerifyOriginal).await?;
    }
    let at_ms = store
        .finish_audio_restoration(&mut unit, &journal, at_ms)
        .await?
        .ok_or(RecoverOwnedAudioError::JournalConflict)?;
    unit.commit().await?;
    Ok(restored(&journal, at_ms))
}

async fn reconcile<S: AudioRestorationStore>(
    store: &S,
    held: &GuardedAudioRecovery,
    approval: &ApprovedAudioRemoval,
    at_ms: i64,
) -> Result<AudioRemovalJournal, RecoverOwnedAudioError> {
    use AudioRecoveryState::*;
    let report = held.report();
    let mut journal = report.journal.clone();
    exact_approval(&journal, approval)?;
    if journal.settled_at_ms.is_some() {
        return Err(RecoverOwnedAudioError::AlreadySettled);
    }
    check_dependencies(report, true)?;
    if journal.restoring_at_ms.is_some() {
        return Err(RecoverOwnedAudioError::JournalConflict);
    }
    let mut transferred = None;
    for (entry, seen) in journal.entries.iter().zip(&report.tracks) {
        match (entry.state, seen.location()) {
            (Pending, AudioRecoveryLocation::OriginalOnly)
            | (Staged, AudioRecoveryLocation::StagingOnly) => {}
            (Moving | NeedsAttention, AudioRecoveryLocation::StagingOnly) => {
                transferred = Some(seen);
            }
            _ => return Err(unsafe_track(seen)),
        }
    }
    let Some(seen) = transferred else {
        return Ok(journal);
    };
    let AudioRecoveryName::Verified { changed_ns } = seen.staging else {
        return Err(unsafe_track(seen));
    };
    let ordinal = seen.ordinal as usize;
    let mut unit = checked_unit(store, report, &journal).await?;
    file_action(
        held,
        &journal,
        ordinal,
        changed_ns,
        AudioRecoveryFileAction::SyncStaging,
    )
    .await?;
    let entry = &mut journal.entries[ordinal];
    if !store
        .transition_audio_recovery_entry(
            &mut unit,
            &journal.evidence.id,
            entry,
            AudioRecoveryTransition::ReconcileStaged,
            at_ms,
        )
        .await?
    {
        return Err(RecoverOwnedAudioError::JournalConflict);
    }
    unit.commit().await?;
    entry.state = Staged;
    entry.updated_at_ms = at_ms;
    Ok(journal)
}

pub(super) async fn checked_unit<S: AudioRemovalJournalStore>(
    store: &S,
    report: &AudioRecoveryReport,
    expected: &AudioRemovalJournal,
) -> Result<S::Unit, RecoverOwnedAudioError> {
    let mut unit = store.begin_audio_removal_revalidation().await?;
    let snapshot = store
        .locked_audio_recovery_snapshot(&mut unit, &expected.evidence)
        .await?;
    if snapshot.journal.as_ref() != Some(expected) {
        return Err(RecoverOwnedAudioError::JournalConflict);
    }
    if snapshot.revision != report.dependencies.observed_revision {
        return Err(RecoverOwnedAudioError::StaleInspection);
    }
    if snapshot.active_processing {
        return Err(RecoverOwnedAudioError::DependenciesChanged);
    }
    Ok(unit)
}

pub(super) async fn file_action(
    held: &GuardedAudioRecovery,
    journal: &AudioRemovalJournal,
    ordinal: usize,
    changed_ns: i128,
    action: AudioRecoveryFileAction,
) -> Result<i128, RecoverOwnedAudioError> {
    Ok(held
        .locks()
        .recover_audio_name(AudioRecoveryFileTarget {
            journal,
            ordinal,
            changed_ns,
            action,
        })
        .await?)
}

pub(super) fn check_dependencies(
    report: &AudioRecoveryReport,
    certify: bool,
) -> Result<(), RecoverOwnedAudioError> {
    let deps = &report.dependencies;
    if deps.locators_changed
        || deps.references.incomplete
        || !deps.references.shared_track_ids.is_empty()
        || !deps.blockers.is_empty()
        || deps.processing_scope_changed
        || (certify && (deps.protected || deps.work_changed))
    {
        return Err(RecoverOwnedAudioError::DependenciesChanged);
    }
    Ok(())
}

pub(super) fn exact_approval(
    journal: &AudioRemovalJournal,
    approval: &ApprovedAudioRemoval,
) -> Result<(), RecoverOwnedAudioError> {
    if journal.evidence.id != approval.plan_id
        || journal.reviewed_digest != approval.reviewed_digest
    {
        return Err(RecoverOwnedAudioError::JournalConflict);
    }
    Ok(())
}

pub(super) fn unsafe_track(seen: &AudioRecoveryTrackObservation) -> RecoverOwnedAudioError {
    RecoverOwnedAudioError::UnsafeTrack {
        ordinal: seen.ordinal,
        location: seen.location(),
    }
}

fn restored(journal: &AudioRemovalJournal, at_ms: i64) -> AudioRestorationReceipt {
    AudioRestorationReceipt {
        plan_id: journal.evidence.id.clone(),
        reviewed_digest: journal.reviewed_digest.clone(),
        restored_at_ms: at_ms,
    }
}

pub(super) fn valid_clock(at_ms: i64) -> Result<(), ValidationError> {
    if at_ms < 0 {
        return Err(ValidationError("a valid Unix clock is required".into()));
    }
    Ok(())
}
