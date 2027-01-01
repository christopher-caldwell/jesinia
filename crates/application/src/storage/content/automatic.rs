//! Opt-in maintenance over bounded recording pages and exact removal approvals.
use super::{
    audio::ContentAudioInspectionMode,
    audio_workflow::*,
    evidence::*,
    preview::{ContentDependencySubject, ReadContentDependencies},
    removal::*,
    removal_review::*,
    *,
};
use crate::{
    CapabilityError,
    capture::CaptureRecoveryFiles,
    recording_work::{RecordingWorkAccess, RecordingWorkOwnership},
};
use jesinia_domain::storage::content::{
    AudioRetentionRule, ContentKind, ContentRetentionDecision, ContentRetentionReason,
    TranscriptRetentionRule,
};
use uuid::Uuid;

pub const AUTOMATIC_BATCH_SIZE: u32 = 4;

#[derive(Debug, Clone, Serialize)]
pub struct AutomaticRetentionStatus {
    pub enabled: bool,
    pub has_expiring_rules: bool,
}

impl AutomaticRetentionStatus {
    pub fn preview_only(policy: &ContentRetentionPolicy) -> Self {
        Self {
            enabled: false,
            has_expiring_rules: has_expiry(policy),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomaticResult {
    Removed,
    AlreadyRemoved,
    WaitingForReview,
    Blocked,
    Interrupted,
    Changed,
    Preserved,
}

#[derive(Debug, Clone, Serialize)]
pub struct AutomaticRecordingResult {
    pub recording_id: String,
    pub kind: ContentKind,
    pub result: AutomaticResult,
    pub policy_reason: Option<ContentRetentionReason>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AutomaticRetentionBatch {
    pub status: AutomaticRetentionStatus,
    pub capture_busy: bool,
    pub worker_busy: bool,
    pub examined: usize,
    pub results: Vec<AutomaticRecordingResult>,
    pub next: Option<String>,
    pub next_due_ms: Option<i64>,
}

pub struct AutomaticRetentionJob {
    pub operation_id: String,
    pub review_id: Option<Uuid>,
}

pub struct AutomaticRetentionApproval {
    pub operation_id: String,
    pub review_id: Option<Uuid>,
    pub recording_id: String,
    pub kind: ContentKind,
    pub enabled_token: String,
    pub revision: ContentFactsRevision,
    pub due_at_ms: i64,
}

#[async_trait::async_trait]
pub trait AutomaticRetentionStore:
    ContentRetentionQueries + ContentFactsQueries + RecordingContentFactsQueries
{
    async fn enabled_retention_token(&self) -> Result<Option<String>, PersistenceError>;
    async fn set_retention_token(
        &self,
        token: Option<&str>,
        preview: Option<ContentFactsRevision>,
    ) -> Result<bool, PersistenceError>;
    async fn automatic_job(
        &self,
        recording: &str,
        kind: ContentKind,
    ) -> Result<Option<AutomaticRetentionJob>, PersistenceError>;
    async fn register_automatic_job(
        &self,
        approval: &AutomaticRetentionApproval,
    ) -> Result<bool, PersistenceError>;
    async fn refresh_automatic_job(
        &self,
        operation: &str,
        token: &str,
        revision: ContentFactsRevision,
        due_at_ms: i64,
    ) -> Result<bool, PersistenceError>;
    async fn finish_automatic_job(&self, operation: &str) -> Result<(), PersistenceError>;
}

#[derive(Debug, thiserror::Error)]
pub enum AutomaticRetentionError {
    #[error("automatic retention settings or evidence could not be read")]
    Persistence(#[from] PersistenceError),
    #[error("the saved policy or evidence changed; preview the saved policy again")]
    StalePreview,
    #[error("automatic maintenance worker stopped")]
    Worker(#[source] tokio::task::JoinError),
    #[error("all effective rules keep content indefinitely")]
    AllKeep,
}

pub struct AutomaticRetentionService<S: AudioRemovalJournalStore> {
    store: Arc<S>,
    audio: Arc<RecordingAudioWorkflow<S>>,
    content: ContentRemovalReviewService<S>,
    scope: Arc<dyn OwnedAudioScopeInspection>,
    capture: Arc<dyn CaptureRecoveryFiles>,
    ownership: Arc<dyn RecordingWorkOwnership>,
}

impl<S> AutomaticRetentionService<S>
where
    S: AutomaticRetentionStore
        + TranscriptDeletionStore<Unit = <S as AudioRemovalRevalidationStore>::Unit>
        + AudioRestorationStore
        + AudioLocatorSettlementStore
        + AudioPayloadReleaseStore
        + RecordingAudioOperations
        + AudioRemovalPlanWrites
        + ContentRetentionWrites
        + 'static,
    <S as AudioRemovalRevalidationStore>::Unit: 'static,
{
    pub fn new(
        store: Arc<S>,
        audio: Arc<RecordingAudioWorkflow<S>>,
        content: ContentRemovalReviewService<S>,
        scope: Arc<dyn OwnedAudioScopeInspection>,
        capture: Arc<dyn CaptureRecoveryFiles>,
        ownership: Arc<dyn RecordingWorkOwnership>,
    ) -> Self {
        Self {
            store,
            audio,
            content,
            scope,
            capture,
            ownership,
        }
    }

    pub async fn status(&self) -> Result<AutomaticRetentionStatus, AutomaticRetentionError> {
        let policy = self.store.content_retention_policy().await?;
        let enabled = self.store.enabled_retention_token().await?.is_some();
        Ok(AutomaticRetentionStatus {
            enabled,
            has_expiring_rules: has_expiry(&policy.policy),
        })
    }

    pub async fn enable(
        &self,
        preview: ContentFactsRevision,
    ) -> Result<AutomaticRetentionStatus, AutomaticRetentionError> {
        if !has_expiry(&self.store.content_retention_policy().await?.policy) {
            return Err(AutomaticRetentionError::AllKeep);
        }
        let token = Uuid::new_v4().to_string();
        if !self
            .store
            .set_retention_token(Some(&token), Some(preview))
            .await?
        {
            return Err(AutomaticRetentionError::StalePreview);
        }
        self.status().await
    }

    pub async fn disable(&self) -> Result<AutomaticRetentionStatus, AutomaticRetentionError> {
        self.store.set_retention_token(None, None).await?;
        self.status().await
    }

    pub async fn run_batch(
        self: &Arc<Self>,
        after: Option<&str>,
    ) -> Result<AutomaticRetentionBatch, AutomaticRetentionError> {
        let service = self.clone();
        let after = after.map(str::to_owned);
        tokio::spawn(async move { service.run_batch_inner(after.as_deref()).await })
            .await
            .map_err(AutomaticRetentionError::Worker)?
    }

    async fn run_batch_inner(
        &self,
        after: Option<&str>,
    ) -> Result<AutomaticRetentionBatch, AutomaticRetentionError> {
        let status = self.status().await?;
        let mut batch = AutomaticRetentionBatch {
            status,
            capture_busy: false,
            worker_busy: false,
            examined: 0,
            results: vec![],
            next: None,
            next_due_ms: None,
        };
        if !batch.status.enabled || !batch.status.has_expiring_rules {
            return Ok(batch);
        }
        let Ok(Some(_lease)) = self
            .ownership
            .try_acquire("automatic-retention", RecordingWorkAccess::Exclusive)
            .await
        else {
            batch.worker_busy = true;
            return Ok(batch);
        };
        let Some(token) = self.store.enabled_retention_token().await? else {
            batch.status.enabled = false;
            return Ok(batch);
        };
        if self.capture_available().await.is_err() {
            batch.capture_busy = true;
            return Ok(batch);
        }
        let ReadContentFactsSnapshot::Observed(page) = self
            .store
            .content_facts_snapshot(after, AUTOMATIC_BATCH_SIZE, None)
            .await?
        else {
            return Ok(batch);
        };
        let now = chrono::Utc::now().timestamp_millis();
        for facts in page.recordings {
            if self.capture_available().await.is_err() {
                batch.capture_busy = true;
                return Ok(batch);
            }
            batch.examined += 1;
            let facts = facts.evaluate(&page.saved_policy, now);
            if page.has_more {
                batch.next = Some(facts.recording_id.clone());
            }
            for decision in [facts.audio, facts.transcript].into_iter().flatten() {
                if let ContentRetentionReason::AgeNotReached { eligible_at_ms } = decision.reason {
                    batch.next_due_ms = Some(
                        batch
                            .next_due_ms
                            .map_or(eligible_at_ms, |old| old.min(eligible_at_ms)),
                    );
                }
            }
            let id = &facts.recording_id;
            for (kind, decision) in [
                (ContentKind::Audio, facts.audio),
                (ContentKind::Transcript, facts.transcript),
            ] {
                let job = self.store.automatic_job(id, kind).await?;
                if job.is_none() && !decision.is_some_and(ContentRetentionDecision::is_eligible) {
                    batch.results.push(AutomaticRecordingResult {
                        recording_id: id.clone(),
                        kind,
                        result: AutomaticResult::Preserved,
                        policy_reason: decision.map(|decision| decision.reason),
                    });
                    continue;
                }
                let result = if self.capture_available().await.is_err() {
                    batch.capture_busy = true;
                    return Ok(batch);
                } else {
                    self.execute(id, kind, &token, job)
                        .await
                        .unwrap_or(AutomaticResult::Interrupted)
                };
                batch.results.push(AutomaticRecordingResult {
                    recording_id: id.clone(),
                    kind,
                    result,
                    policy_reason: decision.map(|decision| decision.reason),
                });
                if kind == ContentKind::Audio
                    && !matches!(
                        result,
                        AutomaticResult::Removed | AutomaticResult::AlreadyRemoved
                    )
                {
                    break;
                }
            }
        }
        Ok(batch)
    }

    /// Run one sweep on startup and on explicit wakeups. Only unfinished page
    /// walks and actual future deadlines arm timers. An idle pass waits on
    /// the event channel without polling the library.
    pub async fn schedule(
        self: &Arc<Self>,
        mut wake: tokio::sync::watch::Receiver<()>,
        report: tokio::sync::watch::Sender<Option<AutomaticRetentionBatch>>,
    ) {
        let mut cursor = None;
        let mut due = None::<i64>;
        loop {
            let mut delay = None;
            match self.run_batch(cursor.as_deref()).await {
                Ok(batch) => {
                    if batch.capture_busy
                        || !batch.status.enabled
                        || !batch.status.has_expiring_rules
                    {
                        cursor = None;
                        due = None;
                    } else {
                        cursor.clone_from(&batch.next);
                        if let Some(next_due) = batch.next_due_ms {
                            due = Some(due.map_or(next_due, |old| old.min(next_due)));
                        }
                        delay = if cursor.is_some() {
                            Some(std::time::Duration::from_millis(200))
                        } else {
                            due.take().map(|at| {
                                std::time::Duration::from_millis(
                                    at.saturating_sub(chrono::Utc::now().timestamp_millis())
                                        .max(0) as u64,
                                )
                            })
                        };
                    }
                    report.send_replace(Some(batch));
                }
                Err(_) => {
                    report.send_replace(None);
                    cursor = None;
                    due = None;
                }
            }
            if let Some(delay) = delay {
                tokio::select! {
                    change = wake.changed() => {
                        if change.is_err() { return; }
                        cursor = None;
                        due = None;
                    }
                    () = tokio::time::sleep(delay) => {}
                }
            } else if wake.changed().await.is_err() {
                return;
            }
        }
    }

    async fn capture_available(&self) -> Result<(), CapabilityError> {
        if self.capture.maintenance_available().await? {
            Ok(())
        } else {
            Err(CapabilityError::message("capture is active"))
        }
    }

    async fn execute(
        &self,
        id: &str,
        kind: ContentKind,
        token: &str,
        job: Option<AutomaticRetentionJob>,
    ) -> Result<AutomaticResult, PersistenceError> {
        use AutomaticResult::*;
        let now = chrono::Utc::now().timestamp_millis();
        if self.store.enabled_retention_token().await?.as_deref() != Some(token) {
            return Ok(Changed);
        }
        let ReadContentFactsSnapshot::Observed(mut snapshot) =
            self.store.recording_content_facts(id, None).await?
        else {
            return Ok(Changed);
        };
        let Some(evidence) = snapshot.recordings.pop() else {
            return Ok(Changed);
        };
        let facts = evidence.evaluate(&snapshot.saved_policy, now);
        let decision = match kind {
            ContentKind::Audio => facts.audio,
            ContentKind::Transcript => facts.transcript,
        };
        if facts.protected {
            return Ok(Blocked);
        }
        let mut audio_status = None;
        if kind == ContentKind::Audio {
            if let Some(job) = &job {
                audio_status = match self.audio.operation(&job.operation_id).await {
                    Ok(status) => Some(status),
                    Err(_) => return Ok(Changed),
                };
            } else if let Ok(status) = self.audio.status(id).await
                && let Some(operation) = status.operation
            {
                match operation.phase {
                    RecordingAudioPhase::Removed => return Ok(AlreadyRemoved),
                    RecordingAudioPhase::Staging
                    | RecordingAudioPhase::Restoring
                    | RecordingAudioPhase::Releasing => {
                        return Ok(WaitingForReview);
                    }
                    _ => {}
                }
            }
        }
        if let Some(job) = &job
            && let Some(status) = &audio_status
        {
            match status.phase {
                RecordingAudioPhase::Removed => {
                    self.store.finish_automatic_job(&job.operation_id).await?;
                    return Ok(AlreadyRemoved);
                }
                RecordingAudioPhase::Restored => {
                    self.store.finish_automatic_job(&job.operation_id).await?;
                    return Ok(Changed);
                }
                _ => {}
            }
        }
        let Some(due_at_ms) = due(decision, facts.recorded_at) else {
            return Ok(Changed);
        };
        let due_at_ms = due_at_ms.max(now);
        if kind == ContentKind::Transcript {
            if !matches!(
                facts.category,
                RetentionRecordingCategory::NativeMeeting | RetentionRecordingCategory::Dictation
            ) {
                return Ok(Blocked);
            }
            let subjects = [ContentDependencySubject {
                recording_id: id.into(),
                inspect_transcript: true,
            }];
            match self
                .store
                .content_dependencies(&subjects, snapshot.revision)
                .await?
            {
                ReadContentDependencies::Observed(rows)
                    if rows.len() == 1
                        && !rows[0].saved_corrections
                        && !rows[0].saved_notes
                        && !rows[0].saved_cleanup
                        && rows[0].transcript.as_ref().is_some_and(|text| {
                            text.observed_segments > 0
                                && text.logical_bytes.is_some_and(|bytes| bytes > 0)
                        }) => {}
                _ => return Ok(Blocked),
            }
        }
        if let Some(job) = job {
            if !self
                .store
                .refresh_automatic_job(&job.operation_id, token, snapshot.revision, due_at_ms)
                .await?
            {
                return Ok(Changed);
            }
            return Ok(match kind {
                ContentKind::Audio => {
                    let status = audio_status.expect("registered audio job was read");
                    self.run_audio(status.review.selection, true, now).await?
                }
                ContentKind::Transcript => {
                    let Some(review) = job.review_id else {
                        return Ok(Changed);
                    };
                    let Ok(operation) = Uuid::parse_str(&job.operation_id) else {
                        return Ok(Changed);
                    };
                    self.run_transcript(id, review, operation, now).await?
                }
            });
        }
        match kind {
            ContentKind::Audio => {
                let Ok(RecordingAudioReview::Reviewed(impact)) = self
                    .audio
                    .review_in_mode(id, now, ContentAudioInspectionMode::Preview)
                    .await
                else {
                    return Ok(Blocked);
                };
                let selection = impact.selection;
                if selection.revision != snapshot.revision {
                    return Ok(Changed);
                }
                let approval = AutomaticRetentionApproval {
                    operation_id: selection.plan_id.clone(),
                    review_id: None,
                    recording_id: id.into(),
                    kind,
                    enabled_token: token.into(),
                    revision: snapshot.revision,
                    due_at_ms,
                };
                if !self.store.register_automatic_job(&approval).await? {
                    let _ = self.audio.cancel(selection, now).await;
                    return Ok(Changed);
                }
                self.run_audio(selection, false, now).await
            }
            ContentKind::Transcript => {
                let Ok(scope) = self.scope.owned_audio_scope().await else {
                    return Ok(Blocked);
                };
                let review = Uuid::new_v4();
                let operation = Uuid::new_v4();
                let selected =
                    transcript_deletion_selection(id.into(), scope, review, operation, 0);
                let Ok(SaveContentRemovalReviewOutcome::Saved(_)) = self
                    .content
                    .save(SaveContentRemovalReviewInput {
                        selection: selected.review.clone(),
                        markers: ReviewMarkerProvision::ProvisionStorageMarker,
                        at_ms: now,
                    })
                    .await
                else {
                    return Ok(Blocked);
                };
                let approval = AutomaticRetentionApproval {
                    operation_id: operation.to_string(),
                    review_id: Some(review),
                    recording_id: id.into(),
                    kind,
                    enabled_token: token.into(),
                    revision: snapshot.revision,
                    due_at_ms,
                };
                if !self.store.register_automatic_job(&approval).await? {
                    let _ = self.content.cancel_transcript_deletion(selected, now).await;
                    return Ok(Changed);
                }
                self.run_transcript(id, review, operation, now).await
            }
        }
    }

    async fn run_audio(
        &self,
        selection: AudioReviewSelection,
        previous: bool,
        now: i64,
    ) -> Result<AutomaticResult, PersistenceError> {
        use AutomaticResult::*;
        if self.capture_available().await.is_err() {
            return Ok(WaitingForReview);
        }
        let status = self.audio.operation(&selection.plan_id).await;
        let result = match status {
            Ok(status) if status.phase == RecordingAudioPhase::Reviewed => {
                self.audio.confirm(selection.clone(), now).await
            }
            Ok(_) if previous => self.audio.resume(selection.clone(), now).await,
            other => other,
        };
        Ok(match result {
            Ok(status) if status.phase == RecordingAudioPhase::Removed => {
                self.store.finish_automatic_job(&selection.plan_id).await?;
                Removed
            }
            Ok(status) if status.stop.is_some() => Interrupted,
            Err(_) => {
                if self.audio.cancel(selection.clone(), now).await.is_ok() {
                    self.store.finish_automatic_job(&selection.plan_id).await?;
                    Changed
                } else {
                    Interrupted
                }
            }
            _ => WaitingForReview,
        })
    }

    async fn run_transcript(
        &self,
        id: &str,
        review: Uuid,
        operation: Uuid,
        now: i64,
    ) -> Result<AutomaticResult, PersistenceError> {
        use AutomaticResult::*;
        if self.capture_available().await.is_err() {
            return Ok(WaitingForReview);
        }
        let Ok(scope) = self.scope.owned_audio_scope().await else {
            return Ok(Blocked);
        };
        let selection = transcript_deletion_selection(id.into(), scope, review, operation, 0);
        Ok(
            match self.content.delete_transcript(selection.clone(), now).await {
                Ok(DeleteTranscriptOutcome::Deleted(_)) => {
                    self.store
                        .finish_automatic_job(&operation.to_string())
                        .await?;
                    Removed
                }
                other => {
                    if self
                        .content
                        .cancel_transcript_deletion(selection, now)
                        .await
                        .is_ok()
                    {
                        self.store
                            .finish_automatic_job(&operation.to_string())
                            .await?;
                        if other.is_ok() { Blocked } else { Changed }
                    } else {
                        Interrupted
                    }
                }
            },
        )
    }
}

fn due(decision: Option<ContentRetentionDecision>, time: RetentionRecordingTime) -> Option<i64> {
    match (decision?.reason, time) {
        (ContentRetentionReason::AgeReached { eligible_at_ms }, _) => Some(eligible_at_ms),
        (
            ContentRetentionReason::SuccessfulOutcome { .. },
            RetentionRecordingTime::Known { unix_ms },
        ) => Some(unix_ms),
        _ => None,
    }
}

fn has_expiry(policy: &ContentRetentionPolicy) -> bool {
    policy.defaults.audio != AudioRetentionRule::KeepIndefinitely
        || policy.defaults.transcript != TranscriptRetentionRule::KeepIndefinitely
        || [policy.meeting, policy.dictation].iter().any(|rules| {
            rules
                .audio
                .is_some_and(|rule| rule != AudioRetentionRule::KeepIndefinitely)
                || rules
                    .transcript
                    .is_some_and(|rule| rule != TranscriptRetentionRule::KeepIndefinitely)
        })
}
