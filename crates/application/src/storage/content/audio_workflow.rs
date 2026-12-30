//! Manual audio removal across delivery surfaces. Only confirm can create an intent.
use super::{
    audio::{
        AudioTrackObservation, ContentAudioInspection, ContentAudioInspectionMode,
        ContentAudioService,
    },
    evidence::{ContentFactsRevision, ContentWorkEvidence},
    preview::{ContentActivityInspection, ContentPreviewBlocker},
    removal::*,
    *,
};

#[async_trait]
pub trait RecordingAudioOperations: Send + Sync {
    async fn current_audio_operation(
        &self,
        recording_id: &str,
    ) -> Result<Option<String>, PersistenceError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioReviewSelection {
    pub plan_id: String,
    pub digest: String,
    pub revision: ContentFactsRevision,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewedAudioImpact {
    pub recording_id: String,
    pub selection: AudioReviewSelection,
    pub tracks: Vec<AudioTrackImpact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioTrackImpact {
    pub track_id: String,
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioTrackBlockers {
    pub track_id: String,
    pub blockers: std::collections::BTreeSet<ContentPreviewBlocker>,
    pub observation_issue: Option<super::audio::AudioInspectionIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RecordingAudioReview {
    Reviewed(ReviewedAudioImpact),
    Blocked {
        recording_id: String,
        blockers: Vec<OwnedAudioBlocker>,
        work: ContentWorkEvidence,
        tracks: Vec<AudioTrackBlockers>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingAudioPhase {
    Reviewed,
    Cancelled,
    Staging,
    Restoring,
    Restored,
    Releasing,
    Removed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingAudioOperation {
    pub review: ReviewedAudioImpact,
    pub phase: RecordingAudioPhase,
    pub staged_tracks: usize,
    pub verified_unlinks: usize,
    pub absent_after_intent: usize,
    pub can_restore: bool,
    pub can_resume: bool,
    pub stop: Option<AudioWorkflowStop>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingAudioStatus {
    pub protection: ContentProtectionSnapshot,
    pub operation: Option<RecordingAudioOperation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioWorkflowStop {
    StagingInterrupted,
    RestoreBeforeReview,
    ReconciliationBlocked,
    SettlementBlocked,
    ReleaseBlocked,
    RestoreBlocked,
}

impl std::fmt::Display for AudioWorkflowStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::StagingInterrupted => "Staging stopped. Check recovery before continuing.",
            Self::RestoreBeforeReview => "Some tracks never moved. Restore the audio before reviewing removal again.",
            Self::ReconciliationBlocked => "The staged files could not be verified. Try restoring the audio.",
            Self::SettlementBlocked => "Audio is staged, but playback could not be cleared. Retry or restore after resolving the conflict.",
            Self::ReleaseBlocked => "Playback is unavailable. Some recovery files could not be released. Retry after resolving the conflict.",
            Self::RestoreBlocked => "Restoration stopped. Resolve the file or recording conflict and retry.",
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AudioWorkflowError {
    #[error(transparent)]
    Protection(#[from] ReadContentProtectionError),
    #[error(transparent)]
    SetProtection(#[from] SetContentProtectionError),
    #[error(transparent)]
    Review(#[from] ReviewOwnedAudioError),
    #[error(transparent)]
    ReadPlan(#[from] ReadAudioRemovalPlanError),
    #[error(transparent)]
    Cancel(#[from] CancelAudioRemovalPlanError),
    #[error(transparent)]
    Discovery(#[from] DiscoverAudioRecoveryError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error("Unable to verify the selected audio storage scope.")]
    Storage(#[source] crate::CapabilityError),
    #[error("The supplied review ID, digest, or revisions do not match.")]
    ReviewMismatch,
    #[error("The selected review belongs to another storage root or library.")]
    ScopeChanged,
    #[error("This audio operation has no committed intent to resume or restore.")]
    IntentRequired,
    #[error("This audio operation has changed. Read its status before continuing.")]
    StateChanged,
    #[error(transparent)]
    Start(#[from] StageOwnedAudioError),
}

pub struct RecordingAudioWorkflow<S: AudioRemovalJournalStore> {
    scope: Arc<dyn OwnedAudioScopeInspection>,
    store: Arc<S>,
    retention: ContentRetentionService,
    review: AudioRemovalReviewService,
    locked: LockedAudioRemovalService<S>,
    recovery: AudioRecoveryService,
    restore: AudioRestorationService<S>,
    settle: AudioLocatorSettlementService<S>,
    release: AudioPayloadReleaseService<S>,
    unlink: Arc<dyn AudioPayloadReleaseAction>,
}

impl<S> RecordingAudioWorkflow<S>
where
    S: AudioRestorationStore
        + AudioLocatorSettlementStore
        + AudioPayloadReleaseStore
        + RecordingAudioOperations
        + AudioRemovalPlanWrites
        + ContentRetentionQueries
        + ContentRetentionWrites
        + 'static,
    S::Unit: 'static,
{
    pub fn new<F>(
        store: Arc<S>,
        filesystem: Arc<F>,
        activity: Arc<dyn ContentActivityInspection>,
        locking: Arc<dyn AudioRemovalLocking>,
        unlink: Arc<dyn AudioPayloadReleaseAction>,
    ) -> Self
    where
        F: ContentAudioInspection + OwnedAudioScopeInspection + 'static,
    {
        Self {
            review: AudioRemovalReviewService::new(
                store.clone(),
                ContentAudioService::new(store.clone(), filesystem.clone()),
                store.clone(),
                activity,
                filesystem.clone(),
                store.clone(),
                store.clone(),
            ),
            retention: ContentRetentionService::new(store.clone(), store.clone()),
            locked: LockedAudioRemovalService::new(store.clone(), locking.clone()),
            recovery: AudioRecoveryService::new(store.clone(), locking.clone()),
            restore: AudioRestorationService::new(store.clone(), locking.clone()),
            settle: AudioLocatorSettlementService::new(store.clone(), locking.clone()),
            release: AudioPayloadReleaseService::new(store.clone(), locking),
            scope: filesystem,
            store,
            unlink,
        }
    }

    pub async fn status(
        &self,
        recording_id: &str,
    ) -> Result<RecordingAudioStatus, AudioWorkflowError> {
        let protection = self.retention.protection(recording_id).await?;
        let operation = match self.store.current_audio_operation(recording_id).await? {
            Some(id) => Some(self.operation(&id).await?),
            None => None,
        };
        Ok(RecordingAudioStatus {
            protection,
            operation,
        })
    }

    pub async fn discover(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<AudioRecoveryPage, AudioWorkflowError> {
        Ok(self.recovery.discover(after, limit).await?)
    }

    pub async fn set_protection(
        &self,
        input: SetContentProtectionInput,
    ) -> Result<ContentProtectionSnapshot, AudioWorkflowError> {
        Ok(self.retention.set_protection(input).await?)
    }

    pub async fn review(
        &self,
        recording_id: &str,
        at_ms: i64,
    ) -> Result<RecordingAudioReview, AudioWorkflowError> {
        self.review_in_mode(
            recording_id,
            at_ms,
            ContentAudioInspectionMode::ManualRecordingReview,
        )
        .await
    }

    pub(super) async fn review_in_mode(
        &self,
        recording_id: &str,
        at_ms: i64,
        mode: ContentAudioInspectionMode,
    ) -> Result<RecordingAudioReview, AudioWorkflowError> {
        Ok(
            match self
                .review
                .review_in_mode(recording_id, at_ms, mode)
                .await?
            {
                ReviewOwnedAudioOutcome::Reviewed(plan) => {
                    RecordingAudioReview::Reviewed(impact(&plan))
                }
                ReviewOwnedAudioOutcome::Blocked(report) => RecordingAudioReview::Blocked {
                    recording_id: report.recording_id,
                    blockers: report.blockers,
                    work: report.work,
                    tracks: report
                        .tracks
                        .into_iter()
                        .map(|track| AudioTrackBlockers {
                            track_id: track.reference.track_id,
                            blockers: track.blockers,
                            observation_issue: match track.observation {
                                Some(AudioTrackObservation::Uncertain { reason }) => Some(reason),
                                _ => None,
                            },
                        })
                        .collect(),
                },
            },
        )
    }

    pub async fn operation(&self, id: &str) -> Result<RecordingAudioOperation, AudioWorkflowError> {
        let plan = self.scoped_plan(id).await?;
        let journal = self.store.audio_removal_journal(id).await?;
        operation(&plan, journal.as_ref(), None)
    }

    pub async fn cancel(
        &self,
        selection: AudioReviewSelection,
        at_ms: i64,
    ) -> Result<RecordingAudioOperation, AudioWorkflowError> {
        self.check(&selection).await?;
        if self
            .store
            .audio_removal_journal(&selection.plan_id)
            .await?
            .is_some()
        {
            return Err(AudioWorkflowError::StateChanged);
        }
        let plan = self.review.cancel(&selection.plan_id, at_ms).await?;
        operation(&plan, None, None)
    }

    pub async fn confirm(
        &self,
        selection: AudioReviewSelection,
        at_ms: i64,
    ) -> Result<RecordingAudioOperation, AudioWorkflowError> {
        let plan = self.check(&selection).await?;
        let approved = approval(&selection);
        if let Some(journal) = self.store.audio_removal_journal(&selection.plan_id).await? {
            // Confirm retries are status reads. Only an explicit resume may
            // continue a committed operation after an interrupted invocation.
            return operation(&plan, Some(&journal), None);
        }
        match self.locked.stage_approved(approved.clone(), at_ms).await {
            Ok(staging) if staging.stop.is_some() => {
                self.stopped(&plan, AudioWorkflowStop::StagingInterrupted)
                    .await
            }
            Ok(_) => self.finish(&plan, approved, at_ms, false).await,
            Err(error) => {
                if let Some(journal) = self.store.audio_removal_journal(&selection.plan_id).await? {
                    return operation(
                        &plan,
                        Some(&journal),
                        Some(AudioWorkflowStop::StagingInterrupted),
                    );
                }
                Err(error.into())
            }
        }
    }

    pub async fn resume(
        &self,
        selection: AudioReviewSelection,
        at_ms: i64,
    ) -> Result<RecordingAudioOperation, AudioWorkflowError> {
        let plan = self.check(&selection).await?;
        let status = self.operation(&selection.plan_id).await?;
        match status.phase {
            RecordingAudioPhase::Removed | RecordingAudioPhase::Restored => Ok(status),
            RecordingAudioPhase::Restoring => Err(AudioWorkflowError::StateChanged),
            RecordingAudioPhase::Staging | RecordingAudioPhase::Releasing => {
                self.finish(&plan, approval(&selection), at_ms, true).await
            }
            _ => Err(AudioWorkflowError::IntentRequired),
        }
    }

    pub async fn restore(
        &self,
        selection: AudioReviewSelection,
        at_ms: i64,
    ) -> Result<RecordingAudioOperation, AudioWorkflowError> {
        let plan = self.check(&selection).await?;
        let status = self.operation(&selection.plan_id).await?;
        match status.phase {
            RecordingAudioPhase::Restored => return Ok(status),
            RecordingAudioPhase::Releasing | RecordingAudioPhase::Removed => {
                return Err(AudioWorkflowError::StateChanged);
            }
            RecordingAudioPhase::Staging | RecordingAudioPhase::Restoring => {}
            _ => return Err(AudioWorkflowError::IntentRequired),
        }
        if self
            .restore
            .restore(approval(&selection), at_ms)
            .await
            .is_err()
        {
            return self.stopped(&plan, AudioWorkflowStop::RestoreBlocked).await;
        }
        self.operation(&selection.plan_id).await
    }

    async fn finish(
        &self,
        plan: &AudioRemovalPlan,
        approval: ApprovedAudioRemoval,
        at_ms: i64,
        resume: bool,
    ) -> Result<RecordingAudioOperation, AudioWorkflowError> {
        let journal = self
            .store
            .audio_removal_journal(&approval.plan_id)
            .await?
            .ok_or(AudioWorkflowError::IntentRequired)?;
        if journal.settled_at_ms.is_none() && journal.restored_at_ms.is_none() {
            if journal
                .entries
                .iter()
                .any(|entry| entry.state == AudioRecoveryState::Pending)
            {
                return operation(
                    plan,
                    Some(&journal),
                    Some(AudioWorkflowStop::RestoreBeforeReview),
                );
            }
            if resume
                && journal
                    .entries
                    .iter()
                    .any(|entry| entry.state != AudioRecoveryState::Staged)
                && self
                    .restore
                    .reconcile_staged(approval.clone(), at_ms)
                    .await
                    .is_err()
            {
                return self
                    .stopped(plan, AudioWorkflowStop::ReconciliationBlocked)
                    .await;
            }
            if self.settle.settle(approval.clone(), at_ms).await.is_err() {
                return self
                    .stopped(plan, AudioWorkflowStop::SettlementBlocked)
                    .await;
            }
        }
        let result = self
            .release
            .release_all_remaining(approval, at_ms, self.unlink.clone())
            .await;
        let stopped = !matches!(result, Ok(progress) if progress.released_at_ms.is_some());
        if stopped {
            return self.stopped(plan, AudioWorkflowStop::ReleaseBlocked).await;
        }
        self.operation(&plan.evidence.id).await
    }

    async fn stopped(
        &self,
        plan: &AudioRemovalPlan,
        reason: AudioWorkflowStop,
    ) -> Result<RecordingAudioOperation, AudioWorkflowError> {
        let journal = self
            .store
            .audio_removal_journal(&plan.evidence.id)
            .await?
            .ok_or(AudioWorkflowError::StateChanged)?;
        operation(plan, Some(&journal), Some(reason))
    }

    async fn scoped_plan(&self, id: &str) -> Result<AudioRemovalPlan, AudioWorkflowError> {
        let plan = self.review.show(id).await?;
        if self
            .scope
            .owned_audio_scope()
            .await
            .map_err(AudioWorkflowError::Storage)?
            != plan.evidence.scope
        {
            return Err(AudioWorkflowError::ScopeChanged);
        }
        Ok(plan)
    }

    async fn check(
        &self,
        selection: &AudioReviewSelection,
    ) -> Result<AudioRemovalPlan, AudioWorkflowError> {
        let plan = self.scoped_plan(&selection.plan_id).await?;
        if plan.digest != selection.digest
            || plan.evidence.revision != selection.revision
            || plan
                .evidence
                .computed_digest()
                .map_err(PersistenceError::new)?
                != plan.digest
        {
            return Err(AudioWorkflowError::ReviewMismatch);
        }
        Ok(plan)
    }
}

fn approval(selection: &AudioReviewSelection) -> ApprovedAudioRemoval {
    ApprovedAudioRemoval {
        plan_id: selection.plan_id.clone(),
        reviewed_digest: selection.digest.clone(),
    }
}

fn impact(plan: &AudioRemovalPlan) -> ReviewedAudioImpact {
    ReviewedAudioImpact {
        recording_id: plan.evidence.recording_id.clone(),
        selection: AudioReviewSelection {
            plan_id: plan.evidence.id.clone(),
            digest: plan.digest.clone(),
            revision: plan.evidence.revision,
        },
        tracks: plan
            .evidence
            .tracks
            .iter()
            .map(|track| AudioTrackImpact {
                track_id: track.track_id.clone(),
                logical_bytes: track.logical_bytes,
                allocated_bytes: track.allocated_bytes,
            })
            .collect(),
    }
}

fn operation(
    plan: &AudioRemovalPlan,
    journal: Option<&AudioRemovalJournal>,
    stop: Option<AudioWorkflowStop>,
) -> Result<RecordingAudioOperation, AudioWorkflowError> {
    use RecordingAudioPhase::*;
    let mut result = RecordingAudioOperation {
        review: impact(plan),
        phase: Reviewed,
        staged_tracks: 0,
        verified_unlinks: 0,
        absent_after_intent: 0,
        can_restore: false,
        can_resume: false,
        stop,
    };
    let Some(journal) = journal else {
        result.phase = match plan.state {
            AudioRemovalPlanState::Reviewed | AudioRemovalPlanState::CompetingIntent => Reviewed,
            AudioRemovalPlanState::Cancelled { .. } => Cancelled,
            _ => return Err(AudioWorkflowError::StateChanged),
        };
        return Ok(result);
    };
    if journal.reviewed_digest != plan.digest || journal.evidence != plan.evidence {
        return Err(AudioWorkflowError::ReviewMismatch);
    }
    result.phase = if journal.restored_at_ms.is_some() {
        Restored
    } else if journal.released_at_ms.is_some() {
        Removed
    } else if journal.settled_at_ms.is_some() {
        Releasing
    } else if journal.restoring_at_ms.is_some() {
        Restoring
    } else {
        Staging
    };
    result.staged_tracks = journal
        .entries
        .iter()
        .filter(|entry| entry.state == AudioRecoveryState::Staged)
        .count();
    for completion in journal
        .payload_releases
        .iter()
        .filter_map(|entry| entry.completion)
    {
        match completion.outcome {
            AudioPayloadReleaseOutcome::VerifiedUnlink => result.verified_unlinks += 1,
            AudioPayloadReleaseOutcome::AbsenceAfterIntent => result.absent_after_intent += 1,
        }
    }
    result.can_restore = matches!(result.phase, Staging | Restoring);
    result.can_resume = result.phase == Releasing
        || (result.phase == Staging
            && journal
                .entries
                .iter()
                .all(|entry| entry.state != AudioRecoveryState::Pending));
    if result.stop.is_none() && result.phase == Staging && !result.can_resume {
        result.stop = Some(AudioWorkflowStop::RestoreBeforeReview);
    }
    if matches!(result.phase, Removed | Restored) {
        result.stop = None;
    }
    Ok(result)
}
