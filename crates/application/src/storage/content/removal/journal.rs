//! Durable owned-audio intent and the writer boundary for a single transfer.
use super::*;
use std::future::Future;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRecoveryState {
    Pending,
    Moving,
    Staged,
    NeedsAttention,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRecoveryEntry {
    pub ordinal: u32,
    pub track_id: String,
    pub staging_relative_path: String,
    pub state: AudioRecoveryState,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRemovalJournal {
    /// The plan ID is also the operation ID. The journal retains the complete
    /// reviewed evidence independently of live track locators.
    pub evidence: AudioRemovalEvidence,
    pub reviewed_digest: String,
    pub intended_at_ms: i64,
    pub restoring_at_ms: Option<i64>,
    pub restored_at_ms: Option<i64>,
    pub settled_at_ms: Option<i64>,
    pub entries: Vec<AudioRecoveryEntry>,
    pub payload_releases: Vec<AudioPayloadReleaseEntry>,
    pub released_at_ms: Option<i64>,
}

impl AudioRemovalJournal {
    /// A staged prefix can end with one interrupted entry and a pending tail.
    /// Settlement also requires every entry to remain durably staged.
    pub fn has_consistent_recovery_sequence(&self) -> bool {
        self.entries
            .iter()
            .skip_while(|entry| entry.state == AudioRecoveryState::Staged)
            .skip(1)
            .all(|entry| entry.state == AudioRecoveryState::Pending)
            && (self.settled_at_ms.is_none()
                || self
                    .entries
                    .iter()
                    .all(|entry| entry.state == AudioRecoveryState::Staged))
    }

    pub fn staging_path(plan_id: &str, ordinal: u32) -> String {
        format!(".owned-audio-recovery/{plan_id}/files/{ordinal}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioRecoveryTransition {
    ReconcileStaged,
    Prepare,
    Stage,
    NeedsAttention,
}

impl AudioRecoveryTransition {
    pub fn states(self, current: AudioRecoveryState) -> (AudioRecoveryState, AudioRecoveryState) {
        use AudioRecoveryState::*;
        match self {
            Self::ReconcileStaged if current == NeedsAttention => (NeedsAttention, Staged),
            Self::ReconcileStaged => (Moving, Staged),
            Self::Prepare => (Pending, Moving),
            Self::Stage => (Moving, Staged),
            Self::NeedsAttention => (Moving, NeedsAttention),
        }
    }
}

pub struct AudioRecoverySnapshot {
    pub journal: Option<AudioRemovalJournal>,
    pub revision: ContentFactsRevision,
    pub active_processing: bool,
}

#[async_trait]
pub trait AudioRemovalJournalQueries: Send + Sync {
    async fn audio_removal_journal(
        &self,
        plan_id: &str,
    ) -> Result<Option<AudioRemovalJournal>, PersistenceError>;
}

#[async_trait]
pub trait AudioRemovalJournalStore:
    AudioRemovalJournalQueries + AudioRemovalRevalidationStore
{
    async fn reserve_audio_removal(
        &self,
        unit: &mut Self::Unit,
        plan: &AudioRemovalPlan,
        at_ms: i64,
    ) -> Result<Option<AudioRemovalJournal>, PersistenceError>;

    async fn locked_audio_recovery_snapshot(
        &self,
        unit: &mut Self::Unit,
        evidence: &AudioRemovalEvidence,
    ) -> Result<AudioRecoverySnapshot, PersistenceError>;

    async fn transition_audio_recovery_entry(
        &self,
        unit: &mut Self::Unit,
        plan_id: &str,
        entry: &AudioRecoveryEntry,
        transition: AudioRecoveryTransition,
        at_ms: i64,
    ) -> Result<bool, PersistenceError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RecordAudioRemovalIntentError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Inspection(#[from] CapabilityError),
    #[error("the reviewed file or filesystem ownership has changed")]
    ChangedTarget,
    #[error("a reviewed source is on another volume from its proposed staging location")]
    OtherVolume,
    #[error("the reviewed plan or recording is no longer available for reservation")]
    ReservationConflict,
}

#[derive(Debug, thiserror::Error)]
pub enum AudioRemovalMoveError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Inspection(#[from] CapabilityError),
    #[error("the selected library differs from the audio removal journal")]
    ScopeChanged,
    #[error("the committed audio removal intent or journal entry has changed")]
    JournalConflict,
    #[error("another audio recovery entry must be resolved before staging this track")]
    OutOfOrder,
    #[error("processing is active for the recording")]
    ActiveProcessing,
    #[error("content settings or dependency evidence changed after the removal intent")]
    StaleRevision {
        expected: ContentFactsRevision,
        actual: ContentFactsRevision,
    },
    #[error("the reviewed file or filesystem ownership has changed")]
    ChangedTarget,
}

pub struct HeldAudioRemovalIntent {
    committed: Arc<CommittedAudioRemoval>,
    journal: AudioRemovalJournal,
}

/// One in-memory staging authorization. A durable Moving entry without its
/// ticket must be reconciled against both paths before any retry.
pub struct PreparedAudioMove {
    committed: Arc<CommittedAudioRemoval>,
    entry: AudioRecoveryEntry,
}

/// Supplied only inside the guarded per-move writer transaction.
pub struct AudioMoveAccess {
    pub(super) committed: Arc<CommittedAudioRemoval>,
    pub(super) entry: AudioRecoveryEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioMoveResult {
    Staged,
    NeedsAttention,
}

impl<U: AudioRemovalRevalidationUnit> RevalidatedAudioRemoval<U> {
    /// Writes intent using the checked revalidation unit. The resulting
    /// session keeps the original filesystem ownership.
    pub async fn record_intent<S: AudioRemovalJournalStore<Unit = U>>(
        mut self,
        store: &S,
        at_ms: i64,
    ) -> Result<HeldAudioRemovalIntent, RecordAudioRemovalIntentError> {
        valid_clock(at_ms)?;
        let plan = self.plan().clone();
        if plan
            .evidence
            .tracks
            .iter()
            .any(|track| track.identity.device != plan.evidence.scope.root_identity.device)
        {
            return Err(RecordAudioRemovalIntentError::OtherVolume);
        }
        if !self.locks().verify_held_targets(&plan.evidence).await? {
            return Err(RecordAudioRemovalIntentError::ChangedTarget);
        }
        let journal = store
            .reserve_audio_removal(self.unit(), &plan, at_ms)
            .await?
            .ok_or(RecordAudioRemovalIntentError::ReservationConflict)?;
        let committed = Arc::new(self.commit().await?);
        Ok(HeldAudioRemovalIntent { committed, journal })
    }
}

impl HeldAudioRemovalIntent {
    pub fn receipt(&self) -> &AudioRemovalJournal {
        &self.journal
    }

    /// Persists Moving before handing out a transfer ticket. No transfer is
    /// permitted by a receipt returned from a reopened library.
    pub async fn prepare_move<S: AudioRemovalJournalStore>(
        &self,
        store: &S,
        ordinal: u32,
        at_ms: i64,
    ) -> Result<PreparedAudioMove, AudioRemovalMoveError> {
        valid_clock(at_ms)?;
        let (mut unit, journal) = begin_move_unit(store, &self.committed).await?;
        let selected = journal
            .entries
            .get(ordinal as usize)
            .ok_or(AudioRemovalMoveError::JournalConflict)?;
        if selected.state != AudioRecoveryState::Pending
            || journal.entries[..ordinal as usize]
                .iter()
                .any(|entry| entry.state != AudioRecoveryState::Staged)
            || journal.entries.iter().any(|entry| {
                matches!(
                    entry.state,
                    AudioRecoveryState::Moving | AudioRecoveryState::NeedsAttention
                )
            })
        {
            return Err(AudioRemovalMoveError::OutOfOrder);
        }
        let entry = transition(
            store,
            &mut unit,
            &journal.evidence.id,
            selected,
            AudioRecoveryTransition::Prepare,
            at_ms,
        )
        .await?;
        unit.commit().await?;
        Ok(PreparedAudioMove {
            committed: self.committed.clone(),
            entry,
        })
    }
}

impl AudioMoveAccess {
    pub fn entry(&self) -> &AudioRecoveryEntry {
        &self.entry
    }

    pub fn track(&self) -> &ReviewedOwnedAudioTrack {
        &self.committed.plan().evidence.tracks[self.entry.ordinal as usize]
    }

    pub fn scope(&self) -> &OwnedAudioScope {
        &self.committed.plan().evidence.scope
    }

    pub fn locks(&self) -> &dyn HeldAudioRemovalLocks {
        self.committed.locks()
    }
}

impl PreparedAudioMove {
    /// Runs a bounded transfer callback under the same writer unit used for
    /// its final checks and journal update. The driver owns the unit and leases
    /// until settlement even when the caller stops awaiting it.
    pub async fn with_move<S, F, Fut>(
        self,
        store: Arc<S>,
        at_ms: i64,
        transfer: F,
    ) -> Result<AudioRecoveryEntry, AudioRemovalMoveError>
    where
        S: AudioRemovalJournalStore + 'static,
        F: FnOnce(AudioMoveAccess) -> Fut + Send + 'static,
        Fut: Future<Output = AudioMoveResult> + Send + 'static,
        S::Unit: 'static,
    {
        self.with_move_receipt(store, at_ms, |access| async move {
            (transfer(access).await, ())
        })
        .await
        .map(|(entry, ())| entry)
    }

    pub(super) async fn with_move_receipt<S, F, Fut, T>(
        self,
        store: Arc<S>,
        at_ms: i64,
        transfer: F,
    ) -> Result<(AudioRecoveryEntry, T), AudioRemovalMoveError>
    where
        S: AudioRemovalJournalStore + 'static,
        F: FnOnce(AudioMoveAccess) -> Fut + Send + 'static,
        Fut: Future<Output = (AudioMoveResult, T)> + Send + 'static,
        S::Unit: 'static,
        T: Send + 'static,
    {
        valid_clock(at_ms)?;
        tokio::spawn(async move {
            let (mut unit, journal) = begin_move_unit(&*store, &self.committed).await?;
            if journal.entries.get(self.entry.ordinal as usize) != Some(&self.entry)
                || self.entry.state != AudioRecoveryState::Moving
            {
                return Err(AudioRemovalMoveError::JournalConflict);
            }

            // Earlier tracks may already be staged. Check the exact source
            // selected by this ticket under the existing anchored locks.
            let mut target = journal.evidence;
            target.tracks = vec![target.tracks[self.entry.ordinal as usize].clone()];
            if !self.committed.locks().verify_held_targets(&target).await? {
                return Err(AudioRemovalMoveError::ChangedTarget);
            }

            let access = AudioMoveAccess {
                committed: self.committed.clone(),
                entry: self.entry.clone(),
            };
            let (result, receipt) = transfer(access).await;
            let change = match result {
                AudioMoveResult::Staged => AudioRecoveryTransition::Stage,
                AudioMoveResult::NeedsAttention => AudioRecoveryTransition::NeedsAttention,
            };
            let entry =
                transition(&*store, &mut unit, &target.id, &self.entry, change, at_ms).await?;
            unit.commit().await?;
            Ok((entry, receipt))
        })
        .await
        .map_err(CapabilityError::new)?
    }
}

async fn begin_move_unit<S: AudioRemovalJournalStore>(
    store: &S,
    held: &CommittedAudioRemoval,
) -> Result<(S::Unit, AudioRemovalJournal), AudioRemovalMoveError> {
    let plan = held.plan();
    if !store
        .matches_audio_removal_library(&plan.evidence.scope)
        .await?
    {
        return Err(AudioRemovalMoveError::ScopeChanged);
    }
    let mut unit = store.begin_audio_removal_revalidation().await?;
    let snapshot = store
        .locked_audio_recovery_snapshot(&mut unit, &plan.evidence)
        .await?;
    let journal = snapshot
        .journal
        .ok_or(AudioRemovalMoveError::JournalConflict)?;
    if journal.evidence != plan.evidence
        || journal.reviewed_digest != plan.digest
        || journal.restoring_at_ms.is_some()
        || journal.settled_at_ms.is_some()
    {
        return Err(AudioRemovalMoveError::JournalConflict);
    }
    if snapshot.active_processing {
        return Err(AudioRemovalMoveError::ActiveProcessing);
    }
    if snapshot.revision != plan.evidence.revision {
        return Err(AudioRemovalMoveError::StaleRevision {
            expected: plan.evidence.revision,
            actual: snapshot.revision,
        });
    }
    Ok((unit, journal))
}

async fn transition<S: AudioRemovalJournalStore>(
    store: &S,
    unit: &mut S::Unit,
    id: &str,
    entry: &AudioRecoveryEntry,
    change: AudioRecoveryTransition,
    at_ms: i64,
) -> Result<AudioRecoveryEntry, AudioRemovalMoveError> {
    if !store
        .transition_audio_recovery_entry(unit, id, entry, change, at_ms)
        .await?
    {
        return Err(AudioRemovalMoveError::JournalConflict);
    }
    let mut entry = entry.clone();
    entry.state = change.states(entry.state).1;
    entry.updated_at_ms = at_ms;
    Ok(entry)
}

fn valid_clock(at_ms: i64) -> Result<(), ValidationError> {
    if at_ms < 0 {
        return Err(ValidationError("a valid Unix clock is required".into()));
    }
    Ok(())
}
