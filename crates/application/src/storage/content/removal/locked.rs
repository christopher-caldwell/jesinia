//! Owned, transaction-scoped revalidation for a reviewed audio plan.
use super::*;
use std::future::Future;

#[derive(Debug, Clone)]
pub struct ApprovedAudioRemoval {
    pub plan_id: String,
    pub reviewed_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioRemovalLeaseKind {
    Storage,
    Playback,
    Models,
    Processing(String),
}

#[derive(Debug, thiserror::Error)]
pub enum AcquireAudioRemovalLocksError {
    #[error("the selected library or storage root differs from the reviewed scope")]
    ScopeChanged,
    #[error("another operation owns an audio removal resource")]
    Busy(AudioRemovalLeaseKind),
    #[error(transparent)]
    Unavailable(#[from] CapabilityError),
}

#[async_trait]
pub trait AudioRemovalLocking: Send + Sync {
    async fn acquire_audio_removal(
        &self,
        scope: &OwnedAudioScope,
        sorted_run_ids: &[String],
    ) -> Result<Arc<dyn HeldAudioRemovalLocks>, AcquireAudioRemovalLocksError>;
}

#[async_trait]
pub trait HeldAudioRemovalLocks: ContentAudioInspection {
    fn scope(&self) -> &OwnedAudioScope;
    fn processing_run_ids(&self) -> &[String];

    async fn stage_audio(&self, target: AudioStagingTarget<'_>) -> Result<(), AudioStageFileError>;

    async fn recover_audio_name(
        &self,
        target: AudioRecoveryFileTarget<'_>,
    ) -> Result<i128, CapabilityError>;

    async fn unlink_reviewed_payload(
        &self,
        access: AudioPayloadReleaseAccess<'_>,
    ) -> Result<(), CapabilityError>;

    async fn verify_payload_release_names(
        &self,
        journal: &AudioRemovalJournal,
        ordinal: u32,
        staging: AudioReleaseStagingCheck,
    ) -> Result<AudioReleaseParents, CapabilityError>;

    async fn inspect_recovery_payloads(
        &self,
        journal: &AudioRemovalJournal,
        locators: &[ContentAudioLocator],
    ) -> Result<AudioRecoveryPayloadObservation, CapabilityError>;

    async fn inspect_recovery_references(
        &self,
        journal: &AudioRemovalJournal,
        references: Vec<ContentAudioReference>,
    ) -> Result<AudioRecoveryReferences, CapabilityError>;

    /// Bounded metadata checks after opening the writer transaction. The full
    /// byte and reference observations precede that transaction.
    async fn verify_held_targets(
        &self,
        evidence: &AudioRemovalEvidence,
    ) -> Result<bool, CapabilityError>;
}

#[async_trait]
pub trait AudioRemovalRevalidationUnit: Send {
    async fn commit(self) -> Result<(), PersistenceError>;
}

#[async_trait]
pub trait OwnedAudioLibraryBinding: Send + Sync {
    async fn matches_audio_removal_library(
        &self,
        scope: &OwnedAudioScope,
    ) -> Result<bool, PersistenceError>;
}

#[async_trait]
pub trait AudioRemovalRevalidationStore:
    OwnedAudioLibraryBinding
    + AudioRemovalPlanQueries
    + RecordingContentFactsQueries
    + ContentAudioQueries
    + ContentPreviewQueries
{
    type Unit: AudioRemovalRevalidationUnit;

    async fn begin_audio_removal_revalidation(&self) -> Result<Self::Unit, PersistenceError>;

    async fn locked_audio_removal_snapshot(
        &self,
        unit: &mut Self::Unit,
        id: &str,
    ) -> Result<(Option<AudioRemovalPlan>, ContentFactsRevision), PersistenceError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RevalidateAudioRemovalError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Acquire(#[from] AcquireAudioRemovalLocksError),
    #[error(transparent)]
    Inspection(#[from] CapabilityError),
    #[error(transparent)]
    Observation(#[from] ReviewOwnedAudioError),
    #[error("audio removal plan was not found")]
    NotFound,
    #[error("audio removal plan has been cancelled")]
    Cancelled,
    #[error("the approved audio removal was already restored")]
    Restored,
    #[error("the approved audio locators were already settled")]
    Settled,
    #[error("an audio removal intent has already been committed for the recording")]
    Reserved,
    #[error("the submitted digest does not match the reviewed evidence")]
    DigestMismatch,
    #[error("the selected library or storage root differs from the reviewed scope")]
    ScopeChanged,
    #[error("content policy or evidence changed since review")]
    StaleRevision {
        expected: ContentFactsRevision,
        actual: ContentFactsRevision,
    },
    #[error("the reviewed audio is blocked")]
    Blocked(Box<BlockedAudioRemoval>),
    #[error("the exact reviewed plan, work or physical audio targets have changed")]
    Changed,
}

pub struct LockedAudioRemovalService<S: AudioRemovalRevalidationStore> {
    pub(super) store: Arc<S>,
    ownership: Arc<dyn AudioRemovalLocking>,
}

/// Owns the writer unit and all filesystem guards. Dropping it without commit
/// rolls back the unit. A future intent write must use this very unit.
pub struct RevalidatedAudioRemoval<U: AudioRemovalRevalidationUnit> {
    unit: U,
    held: CommittedAudioRemoval,
}

/// The writer unit has committed and gone away. The same filesystem guards
/// remain owned for a following staging operation.
pub struct CommittedAudioRemoval {
    plan: AudioRemovalPlan,
    locks: Arc<dyn HeldAudioRemovalLocks>,
}

impl<U: AudioRemovalRevalidationUnit> RevalidatedAudioRemoval<U> {
    pub fn plan(&self) -> &AudioRemovalPlan {
        self.held.plan()
    }

    pub(super) fn locks(&self) -> &dyn HeldAudioRemovalLocks {
        self.held.locks()
    }

    pub fn unit(&mut self) -> &mut U {
        &mut self.unit
    }

    pub async fn commit(self) -> Result<CommittedAudioRemoval, PersistenceError> {
        let Self { unit, held } = self;
        unit.commit().await?;
        Ok(held)
    }
}

impl CommittedAudioRemoval {
    pub fn plan(&self) -> &AudioRemovalPlan {
        &self.plan
    }

    pub fn locks(&self) -> &dyn HeldAudioRemovalLocks {
        &*self.locks
    }
}

impl<S: AudioRemovalRevalidationStore + 'static> LockedAudioRemovalService<S> {
    pub fn new(store: Arc<S>, ownership: Arc<dyn AudioRemovalLocking>) -> Self {
        Self { store, ownership }
    }

    /// Runs the entire handoff in an owned task. Once started, dropping the
    /// awaiting caller cannot release guards while a blocking worker is active.
    /// The continuation is for an already authorized operation.
    pub async fn with_revalidated<T, F, Fut>(
        &self,
        approval: ApprovedAudioRemoval,
        next: F,
    ) -> Result<T, RevalidateAudioRemovalError>
    where
        T: Send + 'static,
        F: FnOnce(RevalidatedAudioRemoval<S::Unit>) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        S::Unit: 'static,
    {
        let service = Self::new(self.store.clone(), self.ownership.clone());
        tokio::spawn(async move {
            let validated = service.revalidate(&approval).await?;
            Ok(next(validated).await)
        })
        .await
        .map_err(CapabilityError::new)?
    }

    async fn revalidate(
        &self,
        approval: &ApprovedAudioRemoval,
    ) -> Result<RevalidatedAudioRemoval<S::Unit>, RevalidateAudioRemovalError> {
        validate_plan_id(&approval.plan_id)?;
        if approval.reviewed_digest.len() != 64
            || !approval
                .reviewed_digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(ValidationError(
                "an exact reviewed audio removal digest is required".into(),
            )
            .into());
        }
        let plan = approved_plan(
            self.store.audio_removal_plan(&approval.plan_id).await?,
            approval,
        )?;
        let evidence = &plan.evidence;
        if !self
            .store
            .matches_audio_removal_library(&evidence.scope)
            .await?
        {
            return Err(RevalidateAudioRemovalError::ScopeChanged);
        }
        let locks = self
            .ownership
            .acquire_audio_removal(&evidence.scope, &evidence.processing_run_ids)
            .await?;
        if locks.scope() != &evidence.scope
            || locks.processing_run_ids() != evidence.processing_run_ids
        {
            return Err(RevalidateAudioRemovalError::ScopeChanged);
        }

        let observer = AudioRemovalObserver {
            facts: self.store.clone(),
            audio: ContentAudioService::new(self.store.clone(), locks.clone()),
            dependencies: self.store.clone(),
        };
        let observed = match observer
            .observe(
                &evidence.recording_id,
                evidence.reviewed_at_ms,
                Some(evidence.revision),
                ObservationActivity::Locked(locks.processing_run_ids()),
                ContentAudioInspectionMode::ManualRecordingReview,
            )
            .await
        {
            Err(ReviewOwnedAudioError::Stale { expected, actual }) => {
                return Err(RevalidateAudioRemovalError::StaleRevision { expected, actual });
            }
            other => other?,
        };
        let Some(tracks) = observed.files else {
            return Err(RevalidateAudioRemovalError::Blocked(Box::new(
                observed.report,
            )));
        };
        if tracks != evidence.tracks
            || observed.report.work != evidence.work
            || observed.processing_run_ids != evidence.processing_run_ids
            || observed.current_revision != evidence.current_revision
        {
            return Err(RevalidateAudioRemovalError::Changed);
        }

        // No connection is held during hashing/reference scans. The final
        // receipt and generation checks below share the intent writer's unit.
        let mut unit = self.store.begin_audio_removal_revalidation().await?;
        let (current_plan, actual) = self
            .store
            .locked_audio_removal_snapshot(&mut unit, &approval.plan_id)
            .await?;
        if approved_plan(current_plan, approval)? != plan {
            return Err(RevalidateAudioRemovalError::Changed);
        }
        if evidence.revision != actual {
            return Err(RevalidateAudioRemovalError::StaleRevision {
                expected: evidence.revision,
                actual,
            });
        }
        if !locks.verify_held_targets(evidence).await? {
            return Err(RevalidateAudioRemovalError::Changed);
        }

        Ok(RevalidatedAudioRemoval {
            unit,
            held: CommittedAudioRemoval { plan, locks },
        })
    }
}

fn approved_plan(
    plan: Option<AudioRemovalPlan>,
    approval: &ApprovedAudioRemoval,
) -> Result<AudioRemovalPlan, RevalidateAudioRemovalError> {
    let plan = plan.ok_or(RevalidateAudioRemovalError::NotFound)?;
    match plan.state {
        AudioRemovalPlanState::Reviewed => {}
        AudioRemovalPlanState::Settled { .. } => return Err(RevalidateAudioRemovalError::Settled),
        AudioRemovalPlanState::Restored { .. } => {
            return Err(RevalidateAudioRemovalError::Restored);
        }
        AudioRemovalPlanState::Cancelled { .. } => {
            return Err(RevalidateAudioRemovalError::Cancelled);
        }
        AudioRemovalPlanState::Reserved | AudioRemovalPlanState::CompetingIntent => {
            return Err(RevalidateAudioRemovalError::Reserved);
        }
    }
    if plan.evidence.id != approval.plan_id || plan.digest != approval.reviewed_digest {
        return Err(RevalidateAudioRemovalError::DigestMismatch);
    }
    Ok(plan)
}
