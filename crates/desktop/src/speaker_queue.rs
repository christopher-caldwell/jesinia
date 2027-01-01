//! Desktop ownership of the durable speaker decision queue.
//!
//! One controller and one sequential runner belong to each open library. Queue
//! execution runs on the Tokio runtime beside the workbench, so it is not part
//! of the workbench's busy state and navigation does not stop it. The next UI
//! slice drives this controller for individual, selected-group and exact
//! suggestion decisions, cancellation, and recording-scoped status reads.
//!
//! This slice composes and tests the controller; the next UI slice consumes
//! these command and refresh methods.
#![allow(dead_code)]
use super::*;
use chrono::{SecondsFormat, Utc};
use jesinia_application::speakers::{
    CancelSpeakerDecisionOutcome, EnqueueSpeakerDecision, EnqueueSpeakerDecisionOutcome,
    RematchCandidate, SpeakerDecisionEvidence, SpeakerDecisionExecutor, SpeakerDecisionKind,
    SpeakerDecisionQueueEntry, SpeakerDecisionQueueRunner, SpeakerDecisionQueueRunnerConfig,
    SpeakerDecisionQueueRunnerError, SpeakerDecisionQueueRunnerEvent, SpeakerDecisionQueueStatus,
    SuggestionQueueAction,
};
use jesinia_domain::ValidationError;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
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

/// Durable queue rows for one recording, at the generation that was applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecordingQueueStatus {
    pub(super) recording_id: String,
    pub(super) generation: u64,
    pub(super) entries: Vec<SpeakerDecisionQueueEntry>,
}

impl RecordingQueueStatus {
    pub(super) fn count(&self, status: SpeakerDecisionQueueStatus) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.status == status)
            .count()
    }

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

#[derive(Default)]
struct RecordingState {
    watched: bool,
    latest_generation: u64,
    status: Option<RecordingQueueStatus>,
}

#[derive(Default)]
struct QueueState {
    next_generation: u64,
    recordings: HashMap<String, RecordingState>,
}

impl QueueState {
    fn begin(&mut self, recording_id: &str) -> QueueRefreshTicket {
        self.next_generation += 1;
        let generation = self.next_generation;
        let state = self.recordings.entry(recording_id.to_owned()).or_default();
        state.watched = true;
        state.latest_generation = generation;
        QueueRefreshTicket {
            recording_id: recording_id.to_owned(),
            generation,
        }
    }

    fn begin_if_watched(&mut self, recording_id: &str) -> Option<QueueRefreshTicket> {
        if !self
            .recordings
            .get(recording_id)
            .is_some_and(|state| state.watched)
        {
            return None;
        }
        Some(self.begin(recording_id))
    }

    fn watched(&self) -> Vec<String> {
        let mut recordings: Vec<_> = self
            .recordings
            .iter()
            .filter(|(_, state)| state.watched)
            .map(|(recording_id, _)| recording_id.clone())
            .collect();
        recordings.sort();
        recordings
    }

    fn is_current(&self, ticket: &QueueRefreshTicket) -> bool {
        self.recordings
            .get(&ticket.recording_id)
            .is_some_and(|state| state.latest_generation == ticket.generation)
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
}

impl QueueInner {
    fn begin_refresh(&self, recording_id: &str) -> QueueRefreshTicket {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .begin(recording_id)
    }

    fn begin_watched_refresh(&self, recording_id: &str) -> Option<QueueRefreshTicket> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .begin_if_watched(recording_id)
    }

    fn watched(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .watched()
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
            .recordings
            .get(recording_id)
            .and_then(|state| state.status.clone())
    }

    async fn read_refresh(
        &self,
        ticket: QueueRefreshTicket,
    ) -> Result<QueueRefresh, DecisionQueueError> {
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
            if !state.is_current(&ticket) {
                false
            } else if let Some(recording) = state.recordings.get_mut(&ticket.recording_id) {
                recording.status = Some(status.clone());
                true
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
        let ticket = self.begin_refresh(recording_id);
        self.read_refresh(ticket).await
    }

    async fn refresh_watched(&self, recording_id: &str) {
        if let Some(ticket) = self.begin_watched_refresh(recording_id) {
            let _ = self.read_refresh(ticket).await;
        }
    }

    async fn refresh_all_watched(&self) {
        for recording_id in self.watched() {
            let ticket = self.begin_refresh(&recording_id);
            let _ = self.read_refresh(ticket).await;
        }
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
            | SpeakerDecisionQueueRunnerEvent::Error { .. } => {
                self.refresh_all_watched().await;
            }
            SpeakerDecisionQueueRunnerEvent::Renewed { .. } => {}
            SpeakerDecisionQueueRunnerEvent::Stopped => {
                self.refresh_all_watched().await;
            }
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

    /// Register a recording for event-driven durable refreshes without waiting
    /// for a read. The next refresh uses this recording's scope.
    pub(super) fn watch_recording(&self, recording_id: &str) -> QueueRefreshTicket {
        self.queue.begin_refresh(recording_id)
    }

    /// Reserve the next refresh generation for one recording. Only this ticket
    /// can replace the cached status when its durable read completes.
    pub(super) fn begin_refresh(&self, recording_id: &str) -> QueueRefreshTicket {
        self.queue.begin_refresh(recording_id)
    }

    /// Whether no newer refresh has superseded this ticket.
    pub(super) fn is_current_refresh(&self, ticket: &QueueRefreshTicket) -> bool {
        self.queue.is_current(ticket)
    }

    /// Read and apply one recording's durable queue rows. A stale ticket reads
    /// the durable rows but never replaces newer status or notifies subscribers.
    pub(super) async fn read_refresh(
        &self,
        ticket: QueueRefreshTicket,
    ) -> Result<QueueRefresh, DecisionQueueError> {
        self.queue.read_refresh(ticket).await
    }

    /// Refresh one recording's queue rows from durable storage.
    pub(super) async fn refresh_recording(
        &self,
        recording_id: &str,
    ) -> Result<QueueRefresh, DecisionQueueError> {
        self.queue.refresh_recording(recording_id).await
    }

    /// The newest applied durable status for a recording, if it has been read.
    pub(super) fn snapshot(&self, recording_id: &str) -> Option<RecordingQueueStatus> {
        self.queue.snapshot(recording_id)
    }

    /// Durable status changes for UI subscribers. A lagging subscriber can
    /// recover by calling `refresh_recording` or reading `snapshot`.
    pub(super) fn subscribe(&self) -> broadcast::Receiver<RecordingQueueStatus> {
        self.queue.updates.subscribe()
    }

    /// Queue an exact individual assignment, or Unknown when `profile_id` is
    /// `None`. Returns after the durable row is written, without waiting for
    /// inference or assignment execution.
    pub(super) async fn enqueue_individual(
        &self,
        detail: &RecordingDetail,
        segment_id: String,
        profile_id: Option<String>,
    ) -> Result<EnqueueSpeakerDecisionOutcome, DecisionQueueError> {
        self.ensure_open()?;
        let item = match profile_id {
            Some(profile_id) => EnqueueSpeakerDecision::from_individual(
                new_decision_id(),
                detail.recording.id.clone(),
                segment_id,
                profile_id,
                detail,
                timestamp(),
            )?,
            None => {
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
        self.enqueue_item(item).await
    }

    /// Queue one exact selected-group assignment from the reviewed detail.
    pub(super) async fn enqueue_group(
        &self,
        detail: &RecordingDetail,
        profile_id: String,
        segment_ids: Vec<String>,
    ) -> Result<EnqueueSpeakerDecisionOutcome, DecisionQueueError> {
        self.ensure_open()?;
        let evidence = SpeakerDecisionEvidence::review(detail, &segment_ids)?;
        let item = EnqueueSpeakerDecision {
            id: new_decision_id(),
            recording_id: detail.recording.id.clone(),
            decision: SpeakerDecisionKind::SelectedGroup {
                profile_id,
                segment_ids,
            },
            evidence,
            enqueued_at: timestamp(),
        };
        item.validate()?;
        self.enqueue_item(item).await
    }

    /// Queue an exact suggestion decision from the candidate and reviewed
    /// detail the person answered. A replacement must name someone else.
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
        self.enqueue_item(item).await
    }

    async fn enqueue_item(
        &self,
        item: EnqueueSpeakerDecision,
    ) -> Result<EnqueueSpeakerDecisionOutcome, DecisionQueueError> {
        self.ensure_open()?;
        let recording_id = item.recording_id.clone();
        let outcome = self.queue.runner.enqueue(&item).await?;
        let _ = self.queue.refresh_recording(&recording_id).await;
        Ok(outcome)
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

    pub(super) fn admission_closed(&self) -> bool {
        self.queue.shutting_down.load(Ordering::Acquire)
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
        if self.admission_closed() {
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
                queue.refresh_all_watched().await;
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
    fn event_classification_keeps_watched_recordings_scoped() {
        let mut state = QueueState::default();
        let _ = state.begin("r1");
        assert!(state.begin_if_watched("r1").is_some());
        assert!(state.begin_if_watched("r2").is_none());
        assert_eq!(state.watched(), vec!["r1".to_owned()]);
        assert_eq!(state.begin("r1").generation, 3);
        assert_eq!(state.recordings[&"r1".to_owned()].latest_generation, 3);
    }
}
