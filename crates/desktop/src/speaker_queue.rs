//! Desktop ownership of the durable speaker decision queue.
//!
//! One controller and one sequential runner belong to each open library. Queue
//! execution runs on the Tokio runtime beside the workbench, so it is not part
//! of the workbench's busy state and navigation does not stop it. The workbench
//! drives individual choices and cancellation through this controller. Only the
//! recording currently shown is watched, so old snapshots are evicted and idle
//! queue events never reread every prior meeting. Shared-model comparisons wait
//! for the whole library queue to be idle and pause new claims during the pass.
use super::*;
use chrono::{SecondsFormat, Utc};
use jesinia_application::LibraryQueries;
use jesinia_application::speakers::{
    CancelSpeakerDecisionOutcome, EnqueueSpeakerDecision, EnqueueSpeakerDecisionOutcome,
    RematchCandidate, SpeakerDecisionEvidence, SpeakerDecisionExecutor, SpeakerDecisionKind,
    SpeakerDecisionOutcome, SpeakerDecisionQueueEntry, SpeakerDecisionQueueRunner,
    SpeakerDecisionQueueRunnerConfig, SpeakerDecisionQueueRunnerError,
    SpeakerDecisionQueueRunnerEvent, SpeakerDecisionQueueStatus, SuggestionQueueAction,
};
use jesinia_domain::ValidationError;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};
use tokio::{
    sync::{Mutex as AsyncMutex, broadcast},
    task::JoinHandle,
};
use uuid::Uuid;

/// A status refresh may race another refresh of the same recording. Only the
/// newest ticket can replace the cached durable status or notify subscribers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct QueueRefreshTicket {
    recording_id: String,
    generation: u64,
}

impl QueueRefreshTicket {
    pub(super) fn recording_id(&self) -> &str {
        &self.recording_id
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }
}

/// Durable queue rows for the current recording, at the generation applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecordingQueueStatus {
    pub(super) recording_id: String,
    pub(super) generation: u64,
    pub(super) entries: Vec<SpeakerDecisionQueueEntry>,
}

impl RecordingQueueStatus {
    #[cfg(test)]
    pub(super) fn count(&self, status: SpeakerDecisionQueueStatus) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.status == status)
            .count()
    }

    #[cfg(test)]
    pub(super) fn all_terminal(&self) -> bool {
        !self.entries.is_empty()
            && self.entries.iter().all(|entry| {
                matches!(
                    entry.status,
                    SpeakerDecisionQueueStatus::Settled | SpeakerDecisionQueueStatus::Cancelled
                )
            })
    }
}

/// Result of reading the durable rows for a refresh ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum QueueRefresh {
    Current(RecordingQueueStatus),
    Stale,
}

/// A retry is only queued while its exact failed row is still current and its
/// original reviewed evidence still matches the recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RetrySpeakerDecisionOutcome {
    Enqueued,
    Stale,
}

/// Holds the shared speaker queue from claiming new work during one
/// comparison pass. Dropping it resumes the runner.
pub(super) struct QueueClaimPause {
    runner: Arc<SpeakerDecisionQueueRunner<SqliteStore>>,
}

impl Drop for QueueClaimPause {
    fn drop(&mut self) {
        self.runner.resume_claims();
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum DecisionQueueError {
    #[error("Speaker decision queue is shutting down")]
    ShuttingDown,
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] jesinia_application::PersistenceError),
    #[error(transparent)]
    Runner(#[from] SpeakerDecisionQueueRunnerError),
}

struct ActiveRecording {
    recording_id: String,
    latest_generation: u64,
    status: Option<RecordingQueueStatus>,
}

#[derive(Default)]
struct QueueState {
    next_generation: u64,
    current: Option<ActiveRecording>,
}

impl QueueState {
    /// Replace the one watched recording. Switching recordings evicts the old
    /// snapshot and makes every older ticket stale.
    fn watch(&mut self, recording_id: &str) -> QueueRefreshTicket {
        self.next_generation += 1;
        let generation = self.next_generation;
        let status = self
            .current
            .as_mut()
            .filter(|current| current.recording_id == recording_id)
            .and_then(|current| current.status.take());
        self.current = Some(ActiveRecording {
            recording_id: recording_id.to_owned(),
            latest_generation: generation,
            status,
        });
        QueueRefreshTicket {
            recording_id: recording_id.to_owned(),
            generation,
        }
    }

    fn unwatch(&mut self, recording_id: &str) -> bool {
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.recording_id == recording_id)
        {
            self.current = None;
            true
        } else {
            false
        }
    }

    fn begin_current(&mut self, recording_id: &str) -> Option<QueueRefreshTicket> {
        let same = self
            .current
            .as_ref()
            .is_some_and(|current| current.recording_id == recording_id);
        if !same {
            return None;
        }
        self.next_generation += 1;
        let generation = self.next_generation;
        if let Some(current) = self.current.as_mut() {
            current.latest_generation = generation;
        }
        Some(QueueRefreshTicket {
            recording_id: recording_id.to_owned(),
            generation,
        })
    }

    fn current_recording(&self) -> Option<&str> {
        self.current
            .as_ref()
            .map(|current| current.recording_id.as_str())
    }

    fn is_current(&self, ticket: &QueueRefreshTicket) -> bool {
        self.current.as_ref().is_some_and(|current| {
            current.recording_id == ticket.recording_id
                && current.latest_generation == ticket.generation
        })
    }

    fn snapshot(&self, recording_id: &str) -> Option<RecordingQueueStatus> {
        self.current
            .as_ref()
            .filter(|current| current.recording_id == recording_id)
            .and_then(|current| current.status.clone())
    }
}

struct QueueInner {
    store: Arc<SqliteStore>,
    runner: Arc<SpeakerDecisionQueueRunner<SqliteStore>>,
    state: Mutex<QueueState>,
    updates: broadcast::Sender<RecordingQueueStatus>,
    shutting_down: AtomicBool,
    shutdown_gate: AsyncMutex<()>,
    watcher: Mutex<Option<JoinHandle<()>>>,
    #[cfg(test)]
    pause: TestEventPause,
    #[cfg(test)]
    lag_recoveries: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    idle_events: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    refresh_log: Mutex<Vec<String>>,
}

impl QueueInner {
    fn watch_recording(&self, recording_id: &str) -> QueueRefreshTicket {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .watch(recording_id)
    }

    fn unwatch_recording(&self, recording_id: &str) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .unwatch(recording_id)
    }

    fn begin_current_refresh(&self, recording_id: &str) -> Option<QueueRefreshTicket> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .begin_current(recording_id)
    }

    fn current_recording(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .current_recording()
            .map(str::to_owned)
    }

    fn is_current(&self, ticket: &QueueRefreshTicket) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_current(ticket)
    }

    fn snapshot(&self, recording_id: &str) -> Option<RecordingQueueStatus> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot(recording_id)
    }

    async fn read_refresh(
        &self,
        ticket: QueueRefreshTicket,
    ) -> Result<QueueRefresh, DecisionQueueError> {
        if !self.is_current(&ticket) {
            return Ok(QueueRefresh::Stale);
        }
        #[cfg(test)]
        self.refresh_log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(ticket.recording_id.clone());
        let entries = self
            .store
            .speaker_decision_queue(&ticket.recording_id)
            .await?;
        let status = RecordingQueueStatus {
            recording_id: ticket.recording_id.clone(),
            generation: ticket.generation,
            entries,
        };
        let applied = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.is_current(&ticket) {
                if let Some(current) = state.current.as_mut() {
                    current.status = Some(status.clone());
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if applied {
            let _ = self.updates.send(status.clone());
            Ok(QueueRefresh::Current(status))
        } else {
            Ok(QueueRefresh::Stale)
        }
    }

    async fn refresh_recording(
        &self,
        recording_id: &str,
    ) -> Result<QueueRefresh, DecisionQueueError> {
        let Some(ticket) = self.begin_current_refresh(recording_id) else {
            return Ok(QueueRefresh::Stale);
        };
        self.read_refresh(ticket).await
    }

    async fn refresh_watched(&self, recording_id: &str) {
        if let Some(ticket) = self.begin_current_refresh(recording_id) {
            let _ = self.read_refresh(ticket).await;
        }
    }

    async fn refresh_current(&self) {
        let Some(recording_id) = self.current_recording() else {
            return;
        };
        self.refresh_watched(&recording_id).await;
    }

    async fn handle_event(&self, event: SpeakerDecisionQueueRunnerEvent) {
        match event {
            SpeakerDecisionQueueRunnerEvent::Claimed { recording_id, .. }
            | SpeakerDecisionQueueRunnerEvent::Settled { recording_id, .. }
            | SpeakerDecisionQueueRunnerEvent::ExecutionError { recording_id, .. } => {
                self.refresh_watched(&recording_id).await;
            }
            SpeakerDecisionQueueRunnerEvent::Recovered { .. }
            | SpeakerDecisionQueueRunnerEvent::Idle
            | SpeakerDecisionQueueRunnerEvent::Error { .. }
            | SpeakerDecisionQueueRunnerEvent::Stopped => {
                #[cfg(test)]
                if matches!(event, SpeakerDecisionQueueRunnerEvent::Idle) {
                    self.idle_events.fetch_add(1, Ordering::AcqRel);
                }
                // Idle and recovery are global events, but only the recording
                // on screen is watched, so prior meetings are never reread.
                self.refresh_current().await;
            }
            SpeakerDecisionQueueRunnerEvent::Renewed { .. } => {}
        }
    }
}

/// The workbench's single queue controller for one desktop library.
#[derive(Clone)]
pub(super) struct SpeakerQueueController {
    queue: Arc<QueueInner>,
}

impl SpeakerQueueController {
    /// Compose and start the one sequential runner for this library, and start
    /// watching its progress notifications. The caller supplies the runtime
    /// whose expression context is entered before startup.
    pub(super) fn start(
        store: Arc<SqliteStore>,
        executor: Arc<SpeakerDecisionExecutor<SqliteStore>>,
        handle: tokio::runtime::Handle,
        owner: impl Into<String>,
    ) -> Result<Self, DecisionQueueError> {
        let runner = Arc::new(SpeakerDecisionQueueRunner::new(
            store.clone(),
            executor,
            SpeakerDecisionQueueRunnerConfig::new(owner),
        )?);
        let _entered = handle.enter();
        runner.start()?;
        let mut receiver = runner.subscribe();
        let (updates, _) = broadcast::channel(64);
        #[cfg(test)]
        let pause = TestEventPause::default();
        let queue = Arc::new(QueueInner {
            store,
            runner,
            state: Mutex::new(QueueState::default()),
            updates,
            shutting_down: AtomicBool::new(false),
            shutdown_gate: AsyncMutex::new(()),
            watcher: Mutex::new(None),
            #[cfg(test)]
            pause,
            #[cfg(test)]
            lag_recoveries: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            idle_events: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            refresh_log: Mutex::new(Vec::new()),
        });
        let weak = Arc::downgrade(&queue);
        let watcher = handle.spawn(async move {
            watch_runner_events(weak, &mut receiver).await;
        });
        queue
            .watcher
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .replace(watcher);
        Ok(Self { queue })
    }

    /// Bind event-driven durable refreshes to the one recording on screen,
    /// evicting any previous recording snapshot.
    pub(super) fn watch_recording(&self, recording_id: &str) -> QueueRefreshTicket {
        self.queue.watch_recording(recording_id)
    }

    /// Evict the current recording after leaving its reader. Late reads for it
    /// become stale and cannot restore its snapshot.
    pub(super) fn unwatch_recording(&self, recording_id: &str) -> bool {
        self.queue.unwatch_recording(recording_id)
    }

    /// Read and apply the watched recording's durable queue rows. A stale
    /// ticket never reads, replaces status, or notifies subscribers.
    pub(super) async fn read_refresh(
        &self,
        ticket: QueueRefreshTicket,
    ) -> Result<QueueRefresh, DecisionQueueError> {
        self.queue.read_refresh(ticket).await
    }

    /// Refresh the watched recording from durable storage. An unwatched
    /// recording is stale and is not resurrected into the cache.
    pub(super) async fn refresh_recording(
        &self,
        recording_id: &str,
    ) -> Result<QueueRefresh, DecisionQueueError> {
        self.queue.refresh_recording(recording_id).await
    }

    /// The newest applied durable status for the watched recording.
    pub(super) fn snapshot(&self, recording_id: &str) -> Option<RecordingQueueStatus> {
        self.queue.snapshot(recording_id)
    }

    /// Durable status changes for UI subscribers while a recording is watched.
    pub(super) fn subscribe(&self) -> broadcast::Receiver<RecordingQueueStatus> {
        self.queue.updates.subscribe()
    }

    /// Runner progress and settlement events. Subscribers still read durable
    /// queue rows before acting on them; an Idle event alone never proves that
    /// a recording's claims are terminal.
    pub(super) fn subscribe_runner_events(
        &self,
    ) -> broadcast::Receiver<SpeakerDecisionQueueRunnerEvent> {
        self.queue.runner.subscribe()
    }

    /// Pause new claims from the shared queue only when every recording is
    /// idle and no claimed execution is still returning. Returns None when
    /// work is pending or running; the queue resumes immediately in that case.
    /// A returned guard keeps the runner paused for the whole comparison pass.
    pub(super) async fn pause_claims_for_rematch_if_idle(
        &self,
    ) -> Result<Option<QueueClaimPause>, DecisionQueueError> {
        self.ensure_open()?;
        self.queue.runner.pause_claims().await;
        let pause = QueueClaimPause {
            runner: self.queue.runner.clone(),
        };
        if self.queue.runner.is_executing()
            || self
                .queue
                .store
                .speaker_decision_queue_has_pending()
                .await?
        {
            return Ok(None);
        }
        Ok(Some(pause))
    }

    /// Build one exact individual assignment, or Unknown when `profile_id` is
    /// `None`, from the reviewed detail without cloning the transcript/history
    /// into the background task. Call `enqueue_prepared` off the render thread.
    pub(super) fn prepare_individual(
        &self,
        detail: &RecordingDetail,
        segment_id: &str,
        profile_id: Option<&str>,
    ) -> Result<EnqueueSpeakerDecision, DecisionQueueError> {
        self.ensure_open()?;
        let item = match profile_id {
            Some(profile_id) => EnqueueSpeakerDecision::from_individual(
                new_decision_id(),
                detail.recording.id.clone(),
                segment_id.to_owned(),
                profile_id.to_owned(),
                detail,
                timestamp(),
            )?,
            None => {
                let segment_id = segment_id.to_owned();
                let evidence =
                    SpeakerDecisionEvidence::review(detail, std::slice::from_ref(&segment_id))?;
                let item = EnqueueSpeakerDecision {
                    id: new_decision_id(),
                    recording_id: detail.recording.id.clone(),
                    decision: SpeakerDecisionKind::Individual {
                        segment_id,
                        profile_id: None,
                    },
                    evidence,
                    enqueued_at: timestamp(),
                };
                item.validate()?;
                item
            }
        };
        Ok(item)
    }

    /// Build one durable decision from the exact rematch candidate shown in
    /// Speaker review. Queue execution rechecks that candidate before writing.
    pub(super) fn prepare_suggestion(
        &self,
        detail: &RecordingDetail,
        candidate: &RematchCandidate,
        action: SuggestionQueueAction,
        replacement_profile_id: Option<String>,
    ) -> Result<EnqueueSpeakerDecision, DecisionQueueError> {
        self.ensure_open()?;
        if candidate.recording_id != detail.recording.id {
            return Err(ValidationError("suggestion belongs to another recording".into()).into());
        }
        let item = EnqueueSpeakerDecision::from_rematch_candidate(
            new_decision_id(),
            candidate.recording_id.clone(),
            candidate,
            action,
            replacement_profile_id,
            detail,
            timestamp(),
        )?;
        Ok(item)
    }

    /// Queue one prepared decision without waiting for inference.
    pub(super) async fn enqueue_prepared(
        &self,
        item: EnqueueSpeakerDecision,
    ) -> Result<EnqueueSpeakerDecisionOutcome, DecisionQueueError> {
        self.ensure_open()?;
        let recording_id = item.recording_id.clone();
        let outcome = self.queue.runner.enqueue(&item).await?;
        let _ = self.queue.refresh_recording(&recording_id).await;
        Ok(outcome)
    }

    /// Retry one exact failed individual row with its original reviewed
    /// evidence. Before enqueue, recheck that this failed row is still the
    /// latest individual decision for its turn and that its exact target still
    /// matches the current recording. The original evidence stays on the retry
    /// row, so writer-time preflight still rejects any later replacement.
    pub(super) async fn retry_failed_individual(
        &self,
        failed_id: &str,
        expected_recording_id: &str,
    ) -> Result<RetrySpeakerDecisionOutcome, DecisionQueueError> {
        self.ensure_open()?;
        let Some(entry) = self.queue.store.speaker_decision_entry(failed_id).await? else {
            return Ok(RetrySpeakerDecisionOutcome::Stale);
        };
        if entry.recording_id != expected_recording_id
            || entry.status != SpeakerDecisionQueueStatus::Settled
            || !matches!(entry.outcome, Some(SpeakerDecisionOutcome::Failed { .. }))
        {
            return Ok(RetrySpeakerDecisionOutcome::Stale);
        }
        let SpeakerDecisionKind::Individual { segment_id, .. } = &entry.decision else {
            return Ok(RetrySpeakerDecisionOutcome::Stale);
        };
        let queue = self
            .queue
            .store
            .speaker_decision_queue(&entry.recording_id)
            .await?;
        let latest = queue.iter().rev().find(|candidate| {
            candidate
                .evidence
                .targets
                .iter()
                .any(|target| target.segment_id == *segment_id)
        });
        if latest.is_none_or(|latest| latest.id != entry.id) {
            return Ok(RetrySpeakerDecisionOutcome::Stale);
        }
        let Some(detail) = self.queue.store.detail(&entry.recording_id).await? else {
            return Ok(RetrySpeakerDecisionOutcome::Stale);
        };
        if detail.recording.id != entry.recording_id
            || entry.evidence.targets.is_empty()
            || !entry
                .evidence
                .targets
                .iter()
                .all(|target| target.matches_detail(&detail))
        {
            return Ok(RetrySpeakerDecisionOutcome::Stale);
        }
        let item = EnqueueSpeakerDecision {
            id: new_decision_id(),
            recording_id: entry.recording_id.clone(),
            decision: entry.decision.clone(),
            evidence: entry.evidence.clone(),
            enqueued_at: timestamp(),
        };
        item.validate()?;
        self.enqueue_prepared(item).await?;
        Ok(RetrySpeakerDecisionOutcome::Enqueued)
    }

    /// Build one exact selected-group assignment from the reviewed detail
    /// without cloning the transcript/history into the background task.
    pub(super) fn prepare_group(
        &self,
        detail: &RecordingDetail,
        profile_id: &str,
        segment_ids: &[String],
    ) -> Result<EnqueueSpeakerDecision, DecisionQueueError> {
        self.ensure_open()?;
        let evidence = SpeakerDecisionEvidence::review(detail, segment_ids)?;
        let item = EnqueueSpeakerDecision {
            id: new_decision_id(),
            recording_id: detail.recording.id.clone(),
            decision: SpeakerDecisionKind::SelectedGroup {
                profile_id: profile_id.to_owned(),
                segment_ids: segment_ids.to_vec(),
            },
            evidence,
            enqueued_at: timestamp(),
        };
        item.validate()?;
        Ok(item)
    }

    /// Queue one exact selected-group assignment from the reviewed detail.
    #[allow(dead_code)] // Used by queue integration tests and delegated callers.
    pub(super) async fn enqueue_group(
        &self,
        detail: &RecordingDetail,
        profile_id: String,
        segment_ids: Vec<String>,
    ) -> Result<EnqueueSpeakerDecisionOutcome, DecisionQueueError> {
        let item = self.prepare_group(detail, &profile_id, &segment_ids)?;
        self.enqueue_prepared(item).await
    }

    /// Queue an exact suggestion decision from the candidate and reviewed
    /// detail the person answered. A replacement must name someone else.
    #[allow(dead_code)] // Connected to suggestion UI in the next slice.
    pub(super) async fn enqueue_suggestion(
        &self,
        detail: &RecordingDetail,
        candidate: &RematchCandidate,
        action: SuggestionQueueAction,
        replacement_profile_id: Option<String>,
    ) -> Result<EnqueueSpeakerDecisionOutcome, DecisionQueueError> {
        self.ensure_open()?;
        let item = EnqueueSpeakerDecision::from_rematch_candidate(
            new_decision_id(),
            detail.recording.id.clone(),
            candidate,
            action,
            replacement_profile_id,
            detail,
            timestamp(),
        )?;
        self.enqueue_prepared(item).await
    }

    /// Cancel one queued or claimed decision by its durable queue ID. The
    /// runner wakes and an executing decision observes the cancellation at its
    /// next safe checkpoint; this call does not wait for extraction to finish.
    pub(super) async fn cancel_decision(
        &self,
        decision_id: &str,
    ) -> Result<CancelSpeakerDecisionOutcome, DecisionQueueError> {
        self.ensure_open()?;
        let outcome = self
            .queue
            .store
            .cancel_speaker_decision(decision_id, &timestamp())
            .await?;
        let recording_id = match &outcome {
            CancelSpeakerDecisionOutcome::Cancelled(entry)
            | CancelSpeakerDecisionOutcome::AlreadyCancelled(entry)
            | CancelSpeakerDecisionOutcome::AlreadySettled(entry) => {
                Some(entry.recording_id.clone())
            }
            CancelSpeakerDecisionOutcome::NotFound => None,
        };
        self.queue.runner.wake();
        if let Some(recording_id) = recording_id {
            let _ = self.queue.refresh_recording(&recording_id).await;
        }
        Ok(outcome)
    }

    /// Stop admitting new controller commands. Runner shutdown waits for the
    /// current decision to settle rather than aborting extraction.
    pub(super) fn close_admission(&self) {
        self.queue.shutting_down.store(true, Ordering::Release);
    }

    /// Safely stop claiming, wait for the current decision to settle, then
    /// stop the event watcher. Repeated and concurrent calls all wait for the
    /// same shutdown to finish.
    pub(super) async fn shutdown(&self) -> Result<(), DecisionQueueError> {
        self.close_admission();
        let _guard = self.queue.shutdown_gate.lock().await;
        let result = self
            .queue
            .runner
            .shutdown()
            .await
            .map_err(DecisionQueueError::Runner);
        let watcher = self
            .queue
            .watcher
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(watcher) = watcher {
            watcher.abort();
            let _ = watcher.await;
        }
        result
    }

    fn ensure_open(&self) -> Result<(), DecisionQueueError> {
        if self.queue.shutting_down.load(Ordering::Acquire) {
            Err(DecisionQueueError::ShuttingDown)
        } else {
            Ok(())
        }
    }

    #[cfg(test)]
    pub(super) fn pause_runner_events(&self) {
        self.queue.pause.paused.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn resume_runner_events(&self) {
        self.queue.pause.paused.store(false, Ordering::Release);
        self.queue.pause.resume.notify_one();
    }

    #[cfg(test)]
    pub(super) async fn wait_runner_events_paused(&self) {
        self.queue.pause.entered.notified().await;
    }

    #[cfg(test)]
    pub(super) fn lag_recoveries(&self) -> usize {
        self.queue.lag_recoveries.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn idle_events(&self) -> usize {
        self.queue.idle_events.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn take_refresh_log(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .queue
                .refresh_log
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

impl Workbench {
    /// Stop admitting queue work and wait for the active decision to settle
    /// before process exit. The render thread never waits synchronously.
    pub(super) fn begin_speaker_queue_shutdown(&mut self, cx: &mut Context<Self>) {
        self.speaker_queue.close_admission();
        if self.queue_shutdown_started {
            return;
        }
        self.queue_shutdown_started = true;
        let queue = self.speaker_queue.clone();
        let handle = self.runtime.spawn(async move { queue.shutdown().await });
        cx.spawn(async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |this, cx| {
                this.queue_shutdown_complete = true;
                let failure = match result {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(format!(
                        "Speaker decisions didn't finish cleanly before quitting. {error}"
                    )),
                    Err(error) => Some(format!(
                        "Speaker decision shutdown task failed before quitting. {error}"
                    )),
                };
                if let Some(message) = failure {
                    this.last_error = Some(message.clone());
                    this.quit.track_failure(message);
                }
                this.finish_quit(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

async fn watch_runner_events(
    weak: Weak<QueueInner>,
    receiver: &mut broadcast::Receiver<SpeakerDecisionQueueRunnerEvent>,
) {
    loop {
        #[cfg(test)]
        if let Some(queue) = weak.upgrade() {
            while queue.pause.paused.load(Ordering::Acquire) {
                queue.pause.entered.notify_one();
                queue.pause.resume.notified().await;
            }
        }
        match receiver.recv().await {
            Ok(event) => {
                let stopped = matches!(event, SpeakerDecisionQueueRunnerEvent::Stopped);
                let Some(queue) = weak.upgrade() else {
                    return;
                };
                queue.handle_event(event).await;
                if stopped {
                    return;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let Some(queue) = weak.upgrade() else {
                    return;
                };
                #[cfg(test)]
                queue.lag_recoveries.fetch_add(1, Ordering::AcqRel);
                queue.refresh_current().await;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct TestEventPause {
    paused: AtomicBool,
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

fn new_decision_id() -> String {
    Uuid::new_v4().to_string()
}

fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn status_counts_and_terminal_state_follow_durable_rows() {
        let entry = |id: &str, status| SpeakerDecisionQueueEntry {
            id: id.into(),
            recording_id: "r".into(),
            decision: SpeakerDecisionKind::Individual {
                segment_id: id.into(),
                profile_id: None,
            },
            evidence: SpeakerDecisionEvidence {
                transcript_revision: 0,
                targets: vec![],
            },
            enqueued_at: "2026-01-01T00:00:00Z".into(),
            status,
            attempts: 0,
            claim: None,
            cancelled_at: None,
            settled_at: None,
            outcome: None,
        };
        let status = RecordingQueueStatus {
            recording_id: "r".into(),
            generation: 1,
            entries: vec![
                entry("a", SpeakerDecisionQueueStatus::Queued),
                entry("b", SpeakerDecisionQueueStatus::Claimed),
                entry("c", SpeakerDecisionQueueStatus::Settled),
                entry("d", SpeakerDecisionQueueStatus::Cancelled),
            ],
        };
        assert_eq!(status.count(SpeakerDecisionQueueStatus::Queued), 1);
        assert_eq!(status.count(SpeakerDecisionQueueStatus::Claimed), 1);
        assert!(!status.all_terminal());
        let mut terminal = status;
        terminal.entries.retain(|entry| {
            matches!(
                entry.status,
                SpeakerDecisionQueueStatus::Settled | SpeakerDecisionQueueStatus::Cancelled
            )
        });
        assert!(terminal.all_terminal());
    }

    #[::core::prelude::v1::test]
    fn watching_one_recording_evicts_the_previous_snapshot_and_ticket() {
        let mut state = QueueState::default();
        let first = state.watch("r1");
        assert!(state.is_current(&first));
        assert_eq!(state.current_recording(), Some("r1"));
        let second = state.watch("r1");
        assert!(!state.is_current(&first));
        assert!(state.is_current(&second));
        let other = state.watch("r2");
        assert!(!state.is_current(&second));
        assert!(state.is_current(&other));
        assert_eq!(state.current_recording(), Some("r2"));
        assert!(state.snapshot("r1").is_none());
        assert!(
            state
                .current
                .as_ref()
                .is_some_and(|current| current.status.is_none())
        );
        assert!(state.unwatch("r2"));
        assert!(!state.unwatch("r1"));
        assert!(!state.is_current(&other));
        assert_eq!(state.current_recording(), None);
    }
}
