//! Read-only discovery and guarded inspection of owned-audio recovery journals.
use super::*;
use std::future::Future;

pub const MAX_AUDIO_RECOVERY_PAGE: u32 = 40;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRecoveryIntentSummary {
    pub plan_id: String,
    pub recording_id: String,
    pub intended_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRecoveryPage {
    pub intents: Vec<AudioRecoveryIntentSummary>,
    pub next_after_plan_id: Option<String>,
}

#[async_trait]
pub trait AudioRecoveryDiscoveryQueries: Send + Sync {
    async fn audio_recovery_intents(
        &self,
        after_plan_id: Option<&str>,
        limit_with_lookahead: u32,
    ) -> Result<Vec<AudioRecoveryIntentSummary>, PersistenceError>;
}

pub trait AudioRecoveryStore:
    OwnedAudioLibraryBinding
    + AudioRecoveryDiscoveryQueries
    + AudioRemovalJournalQueries
    + AudioRemovalPlanQueries
    + RecordingContentFactsQueries
    + ContentAudioQueries
    + ContentPreviewQueries
{
}

impl<T> AudioRecoveryStore for T where
    T: OwnedAudioLibraryBinding
        + AudioRecoveryDiscoveryQueries
        + AudioRemovalJournalQueries
        + AudioRemovalPlanQueries
        + RecordingContentFactsQueries
        + ContentAudioQueries
        + ContentPreviewQueries
{
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRecoveryPayloadIssue {
    UnsafePath,
    Unreadable,
    SymbolicLink,
    NotRegular,
    MultipleLinks,
    OtherDevice,
    WrongIdentity,
    ChangedSizeOrTime,
    DigestMismatch,
    ChangedDuringInspection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AudioRecoveryName {
    Missing,
    Verified {
        // Rename can change ctime. Retain the actual value for recovery's
        // next stability check rather than treating it as reviewed ctime.
        changed_ns: i128,
    },
    Occupied {
        issue: AudioRecoveryPayloadIssue,
    },
    Uncertain {
        issue: AudioRecoveryPayloadIssue,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRecoveryLocation {
    OriginalOnly,
    StagingOnly,
    Conflict,
    Missing,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRecoveryTrackObservation {
    pub ordinal: u32,
    pub original: AudioRecoveryName,
    pub staging: AudioRecoveryName,
}

impl AudioRecoveryTrackObservation {
    pub fn location(&self) -> AudioRecoveryLocation {
        use AudioRecoveryLocation::*;
        use AudioRecoveryName::{Missing as Absent, Occupied, Verified};
        match (&self.original, &self.staging) {
            (Verified { .. }, Absent) => OriginalOnly,
            (Absent, Verified { .. }) => StagingOnly,
            (Verified { .. } | Occupied { .. }, Verified { .. } | Occupied { .. }) => Conflict,
            (Absent, Absent) => Missing,
            _ => Uncertain,
        }
    }
}

pub struct AudioRecoveryPayloadObservation {
    pub tracks: Vec<AudioRecoveryTrackObservation>,
    pub locators_match_managed_layout: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRecoveryReferences {
    pub shared_track_ids: BTreeSet<String>,
    pub incomplete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRecoveryDependencies {
    pub reviewed_revision: ContentFactsRevision,
    pub observed_revision: ContentFactsRevision,
    pub protected: bool,
    pub work: ContentWorkEvidence,
    pub current_revision: Option<i64>,
    pub work_changed: bool,
    pub processing_scope_changed: bool,
    pub current_run_ids: Vec<String>,
    pub locators_changed: bool,
    pub locators_cleared: bool,
    pub blockers: BTreeSet<ContentPreviewBlocker>,
    pub references: AudioRecoveryReferences,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRecoveryReport {
    pub journal: AudioRemovalJournal,
    pub tracks: Vec<AudioRecoveryTrackObservation>,
    pub dependencies: AudioRecoveryDependencies,
}

/// This handoff keeps the original locks alive for an explicit recovery
/// continuation. It has no journal writer or ordinary staging ticket.
pub struct GuardedAudioRecovery {
    report: AudioRecoveryReport,
    locks: Arc<dyn HeldAudioRemovalLocks>,
}

impl GuardedAudioRecovery {
    pub fn report(&self) -> &AudioRecoveryReport {
        &self.report
    }

    pub fn locks(&self) -> &dyn HeldAudioRemovalLocks {
        &*self.locks
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DiscoverAudioRecoveryError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
}

#[derive(Debug, thiserror::Error)]
pub enum InspectAudioRecoveryError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Acquire(#[from] AcquireAudioRemovalLocksError),
    #[error(transparent)]
    Files(#[from] CapabilityError),
    #[error("the audio recovery journal was not found")]
    NotFound,
    #[error("the selected library or root differs from the recovery journal scope")]
    ScopeChanged,
    #[error("the audio recovery journal or reviewed plan changed")]
    JournalConflict,
    #[error("the current processing ownership scope cannot be established")]
    ProcessingScopeUnknown,
    #[error("database evidence changed during inspection")]
    ChangedDuringInspection {
        expected: ContentFactsRevision,
        actual: ContentFactsRevision,
    },
}

pub struct AudioRecoveryService {
    store: Arc<dyn AudioRecoveryStore>,
    ownership: Arc<dyn AudioRemovalLocking>,
}

impl AudioRecoveryService {
    pub fn new(
        store: Arc<dyn AudioRecoveryStore>,
        ownership: Arc<dyn AudioRemovalLocking>,
    ) -> Self {
        Self { store, ownership }
    }

    pub async fn discover(
        &self,
        after_plan_id: Option<&str>,
        limit: u32,
    ) -> Result<AudioRecoveryPage, DiscoverAudioRecoveryError> {
        if !(1..=MAX_AUDIO_RECOVERY_PAGE).contains(&limit) {
            return Err(
                ValidationError("audio recovery discovery requires 1–40 rows".into()).into(),
            );
        }
        if let Some(id) = after_plan_id {
            validate_plan_id(id)?;
        }
        let mut intents = self
            .store
            .audio_recovery_intents(after_plan_id, limit + 1)
            .await?;
        let next_after_plan_id = if intents.len() > limit as usize {
            intents.truncate(limit as usize);
            intents.last().map(|summary| summary.plan_id.clone())
        } else {
            None
        };
        Ok(AudioRecoveryPage {
            intents,
            next_after_plan_id,
        })
    }

    pub async fn journal(
        &self,
        plan_id: &str,
    ) -> Result<AudioRemovalJournal, InspectAudioRecoveryError> {
        validate_plan_id(plan_id)?;
        self.store
            .audio_removal_journal(plan_id)
            .await?
            .ok_or(InspectAudioRecoveryError::NotFound)
    }

    pub async fn inspect(
        &self,
        plan_id: &str,
    ) -> Result<AudioRecoveryReport, InspectAudioRecoveryError> {
        self.with_inspection(plan_id, |inspection| async move { inspection.report })
            .await
    }

    /// Hashing and any explicit continuation retain the acquired guards even
    /// when the caller stops awaiting the worker.
    pub async fn with_inspection<T, F, Fut>(
        &self,
        plan_id: &str,
        next: F,
    ) -> Result<T, InspectAudioRecoveryError>
    where
        T: Send + 'static,
        F: FnOnce(GuardedAudioRecovery) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        let plan_id = plan_id.to_owned();
        let service = Self::new(self.store.clone(), self.ownership.clone());
        tokio::spawn(async move {
            let inspection = service.inspect_guarded(plan_id).await?;
            Ok(next(inspection).await)
        })
        .await
        .map_err(CapabilityError::new)?
    }

    async fn inspect_guarded(
        self,
        plan_id: String,
    ) -> Result<GuardedAudioRecovery, InspectAudioRecoveryError> {
        let journal = self.journal(&plan_id).await?;
        self.validate_journal(&journal).await?;
        let evidence = &journal.evidence;
        if !self
            .store
            .matches_audio_removal_library(&evidence.scope)
            .await?
        {
            return Err(InspectAudioRecoveryError::ScopeChanged);
        }

        // Use a fresh generation. Old global revisions never make a
        // committed intent invisible or prevent a scoped inspection.
        let current = self.store.current_content_audio_revision().await?;
        let deps = self.dependencies(evidence, current).await?;
        let mut run_ids = evidence.processing_run_ids.clone();
        run_ids.extend(deps.processing_run_ids.iter().cloned());
        run_ids.sort_unstable();
        run_ids.dedup();
        if deps.incomplete_processing
            || run_ids.len() > MAX_PREVIEW_PROCESSING_RUNS
            || run_ids
                .iter()
                .any(|id| !uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == *id))
        {
            return Err(InspectAudioRecoveryError::ProcessingScopeUnknown);
        }
        let locks = self
            .ownership
            .acquire_audio_removal(&evidence.scope, &run_ids)
            .await?;
        if locks.scope() != &evidence.scope || locks.processing_run_ids() != run_ids {
            return Err(InspectAudioRecoveryError::ScopeChanged);
        }

        let mut facts = match self
            .store
            .recording_content_facts(&evidence.recording_id, Some(current))
            .await?
        {
            ReadContentFactsSnapshot::Observed(snapshot) => snapshot,
            ReadContentFactsSnapshot::Stale { expected, actual } => {
                return Err(changed(expected, actual));
            }
        };
        let record = facts
            .recordings
            .pop()
            .ok_or(InspectAudioRecoveryError::JournalConflict)?
            .evaluate(&facts.saved_policy, evidence.reviewed_at_ms);
        if record.recording_id != evidence.recording_id
            || facts.has_more
            || !facts.recordings.is_empty()
        {
            return Err(InspectAudioRecoveryError::JournalConflict);
        }
        let ids = [evidence.recording_id.clone()];
        let inventory = match self.store.content_audio_inventory(&ids, current).await? {
            ReadContentAudioInventory::Observed(inventory) => inventory,
            ReadContentAudioInventory::Stale(actual) => return Err(changed(current, actual)),
        };
        let references = self.references(&journal, current, &*locks).await?;
        let files = locks
            .inspect_recovery_payloads(&journal, &inventory.targets)
            .await?;
        if files.tracks.len() != journal.entries.len()
            || files
                .tracks
                .iter()
                .zip(&journal.entries)
                .any(|(track, entry)| track.ordinal != entry.ordinal)
        {
            return Err(InspectAudioRecoveryError::JournalConflict);
        }
        let latest = self.journal(&plan_id).await?;
        self.validate_journal(&latest).await?;
        if latest != journal {
            return Err(InspectAudioRecoveryError::JournalConflict);
        }
        let actual = self.store.current_content_audio_revision().await?;
        if actual != current {
            return Err(changed(current, actual));
        }

        let mut blockers: BTreeSet<_> = common_dependency_blockers(&deps).collect();
        if deps.unfinished_assistance {
            blockers.insert(ContentPreviewBlocker::UnfinishedAssistance);
        }
        if record.work == ContentWorkEvidence::ActiveWork {
            blockers.insert(ContentPreviewBlocker::ActiveProcessing);
        }
        let locators_cleared = journal.settled_at_ms.is_some()
            && inventory.truncated_recordings.is_empty()
            && cleared_locators_match(evidence, &inventory.targets);
        let dependencies = AudioRecoveryDependencies {
            reviewed_revision: evidence.revision,
            observed_revision: current,
            protected: record.protected,
            work_changed: record.work != evidence.work
                || record.current_revision != evidence.current_revision,
            work: record.work,
            current_revision: record.current_revision,
            processing_scope_changed: deps.processing_run_ids != evidence.processing_run_ids,
            current_run_ids: deps.processing_run_ids,
            locators_changed: if journal.settled_at_ms.is_some() {
                !locators_cleared
            } else {
                !inventory.truncated_recordings.is_empty()
                    || !files.locators_match_managed_layout
                    || !locators_match(evidence, &inventory.targets)
            },
            locators_cleared,
            blockers,
            references,
        };
        Ok(GuardedAudioRecovery {
            report: AudioRecoveryReport {
                journal,
                tracks: files.tracks,
                dependencies,
            },
            locks,
        })
    }

    async fn validate_journal(
        &self,
        journal: &AudioRemovalJournal,
    ) -> Result<(), InspectAudioRecoveryError> {
        if !journal.has_consistent_recovery_sequence() {
            return Err(InspectAudioRecoveryError::JournalConflict);
        }
        let plan = self.store.audio_removal_plan(&journal.evidence.id).await?;
        if plan.is_some_and(|plan| {
            plan.state
                == journal
                    .settled_at_ms
                    .map_or(AudioRemovalPlanState::Reserved, |at_ms| {
                        AudioRemovalPlanState::Settled { at_ms }
                    })
                && plan.evidence == journal.evidence
                && plan.digest == journal.reviewed_digest
        }) {
            return Ok(());
        }
        Err(InspectAudioRecoveryError::JournalConflict)
    }

    async fn dependencies(
        &self,
        evidence: &AudioRemovalEvidence,
        current: ContentFactsRevision,
    ) -> Result<ContentDependencies, InspectAudioRecoveryError> {
        let subject = [ContentDependencySubject {
            recording_id: evidence.recording_id.clone(),
            inspect_transcript: false,
        }];
        match self.store.content_dependencies(&subject, current).await? {
            ReadContentDependencies::Stale(actual) => Err(changed(current, actual)),
            ReadContentDependencies::Observed(mut deps)
                if deps.len() == 1 && deps[0].recording_id == evidence.recording_id =>
            {
                let mut dependency = deps
                    .pop()
                    .ok_or(InspectAudioRecoveryError::JournalConflict)?;
                dependency.processing_run_ids.sort_unstable();
                Ok(dependency)
            }
            _ => Err(InspectAudioRecoveryError::JournalConflict),
        }
    }

    async fn references(
        &self,
        journal: &AudioRemovalJournal,
        current: ContentFactsRevision,
        locks: &dyn HeldAudioRemovalLocks,
    ) -> Result<AudioRecoveryReferences, InspectAudioRecoveryError> {
        let mut combined = AudioRecoveryReferences::default();
        let mut after = None;
        loop {
            let batch = match self
                .store
                .content_audio_references(after.as_deref(), current)
                .await?
            {
                ReadContentAudioReferences::Observed(batch) => batch,
                ReadContentAudioReferences::Stale(actual) => return Err(changed(current, actual)),
            };
            let observed = locks
                .inspect_recovery_references(journal, batch.references)
                .await?;
            combined.shared_track_ids.extend(observed.shared_track_ids);
            combined.incomplete |= observed.incomplete;
            let Some(next) = batch.next else {
                return Ok(combined);
            };
            after = Some(next);
        }
    }
}

fn locators_match(evidence: &AudioRemovalEvidence, locators: &[ContentAudioLocator]) -> bool {
    evidence.tracks.len() == locators.len()
        && evidence.tracks.iter().all(|track| {
            locators.iter().any(|locator| {
                locator.reference.recording_id == evidence.recording_id
                    && locator.reference.track_id == track.track_id
                    && locator.reference.path.as_deref() == Some(track.saved_path.as_str())
                    && locator.available
                    && locator.ownership.as_deref() == Some("application_owned")
                    && locator.saved_size_bytes == Some(track.logical_bytes)
                    && locator.saved_modified_unix_ms.map(i128::from)
                        == Some(track.modified_ns.div_euclid(1_000_000))
                    && locator
                        .saved_sha256
                        .as_deref()
                        .is_some_and(|digest| digest.eq_ignore_ascii_case(&track.sha256))
            })
        })
}

fn cleared_locators_match(
    evidence: &AudioRemovalEvidence,
    locators: &[ContentAudioLocator],
) -> bool {
    evidence.tracks.len() == locators.len()
        && evidence.tracks.iter().all(|track| {
            locators.iter().any(|locator| {
                locator.reference.recording_id == evidence.recording_id
                    && locator.reference.track_id == track.track_id
                    && locator.reference.path.as_deref() == Some("")
                    && !locator.available
                    && locator.saved_size_bytes.is_none()
                    && locator.saved_modified_unix_ms.is_none()
                    && locator.intentional_removal_plan_id.as_deref() == Some(evidence.id.as_str())
            })
        })
}

fn changed(
    expected: ContentFactsRevision,
    actual: ContentFactsRevision,
) -> InspectAudioRecoveryError {
    InspectAudioRecoveryError::ChangedDuringInspection { expected, actual }
}
