//! One sequential background consumer for durable speaker decisions.
//!
//! Claims are bounded leases renewed by exact token while slow work runs. The
//! loop sleeps when idle, wakes on enqueue/start, recovers expired claims
//! immediately on startup or when their existing lease expires later, and can
//! pause new claims while another shared-model pass runs.
use super::*;
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast};

#[derive(Debug, Clone)]
pub struct SpeakerDecisionQueueRunnerConfig {
    pub owner: String,
    pub claim_duration: Duration,
    pub renew_every: Duration,
}

impl SpeakerDecisionQueueRunnerConfig {
    pub fn new(owner: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            claim_duration: Duration::from_secs(30),
            renew_every: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SpeakerDecisionQueueRunnerError {
    #[error("invalid queue runner configuration: {0}")]
    InvalidConfig(&'static str),
    #[error("speaker decision queue runner is already running")]
    AlreadyRunning,
    #[error("speaker decision queue runner has stopped")]
    Stopped,
    #[error("speaker decision queue runner task failed: {0}")]
    Task(String),
}

/// Progress and settlement notifications for later UI composition.
#[derive(Debug, Clone)]
pub enum SpeakerDecisionQueueRunnerEvent {
    Recovered {
        count: usize,
    },
    Claimed {
        decision_id: String,
        recording_id: String,
        attempt: u64,
    },
    Renewed {
        decision_id: String,
        expires_at: String,
    },
    Settled {
        decision_id: String,
        recording_id: String,
        outcome: SpeakerDecisionExecution,
    },
    ExecutionError {
        decision_id: String,
        recording_id: String,
        message: String,
    },
    /// No queued work is waiting for this consumer right now. Unexpired claims
    /// (including another owner's or work that expires later) may still exist.
    /// Idle is not a completion signal for a recording and must never trigger a
    /// rematch or other dependent work before durable claims are terminal.
    Idle,
    Error {
        message: String,
    },
    Stopped,
}

struct RunnerInner<E> {
    store: Arc<E>,
    executor: Arc<SpeakerDecisionExecutor<E>>,
    config: SpeakerDecisionQueueRunnerConfig,
    claim_duration: ChronoDuration,
    wake: Notify,
    stop_signal: Notify,
    resume: Notify,
    stopped: AtomicBool,
    pause_depth: AtomicUsize,
    executing: AtomicBool,
    claim_gate: AsyncMutex<()>,
    events: broadcast::Sender<SpeakerDecisionQueueRunnerEvent>,
}

/// Owns one background queue consumer. Dropping it requests a safe stop;
/// explicit shutdown waits for the current decision to settle.
pub struct SpeakerDecisionQueueRunner<E> {
    inner: Arc<RunnerInner<E>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl<E> Drop for SpeakerDecisionQueueRunner<E> {
    fn drop(&mut self) {
        self.inner.stopped.store(true, Ordering::Release);
        self.inner.stop_signal.notify_one();
        self.inner.wake.notify_one();
    }
}

impl<E> SpeakerDecisionQueueRunner<E>
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>
        + SpeakerDecisionQueueStore<E::Unit>
        + SpeakerDecisionQueueQueries
        + SpeakerDecisionQueueWrites
        + RematchHistoryQueries
        + RematchHistoryStore<E::Unit>
        + 'static,
{
    /// Construct the single consumer for one application/library. Start it
    /// explicitly on the application's Tokio runtime.
    pub fn new(
        store: Arc<E>,
        executor: Arc<SpeakerDecisionExecutor<E>>,
        config: SpeakerDecisionQueueRunnerConfig,
    ) -> Result<Self, SpeakerDecisionQueueRunnerError> {
        if config.owner.trim().is_empty() {
            return Err(SpeakerDecisionQueueRunnerError::InvalidConfig(
                "owner cannot be empty",
            ));
        }
        let claim_duration = ChronoDuration::from_std(config.claim_duration).map_err(|_| {
            SpeakerDecisionQueueRunnerError::InvalidConfig("claim duration is too large")
        })?;
        let renewal_duration = ChronoDuration::from_std(config.renew_every).map_err(|_| {
            SpeakerDecisionQueueRunnerError::InvalidConfig("renew interval is too large")
        })?;
        if claim_duration <= ChronoDuration::zero() {
            return Err(SpeakerDecisionQueueRunnerError::InvalidConfig(
                "claim duration must be positive",
            ));
        }
        if duration_overflows_now(claim_duration, renewal_duration) {
            return Err(SpeakerDecisionQueueRunnerError::InvalidConfig(
                "claim or renew duration overflows supported timestamps",
            ));
        }
        if config.renew_every.is_zero() || config.renew_every >= config.claim_duration {
            return Err(SpeakerDecisionQueueRunnerError::InvalidConfig(
                "renew interval must be positive and shorter than the claim duration",
            ));
        }
        let (events, _) = broadcast::channel(128);
        Ok(Self {
            inner: Arc::new(RunnerInner {
                store,
                executor,
                config,
                claim_duration,
                wake: Notify::new(),
                stop_signal: Notify::new(),
                resume: Notify::new(),
                stopped: AtomicBool::new(false),
                pause_depth: AtomicUsize::new(0),
                executing: AtomicBool::new(false),
                claim_gate: AsyncMutex::new(()),
                events,
            }),
            task: Mutex::new(None),
        })
    }

    /// Start the one sequential consumer. Starting twice while active is refused.
    pub fn start(&self) -> Result<(), SpeakerDecisionQueueRunnerError> {
        let mut task = self
            .task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(SpeakerDecisionQueueRunnerError::Stopped);
        }
        if task.as_ref().is_some_and(|handle| !handle.is_finished()) {
            return Err(SpeakerDecisionQueueRunnerError::AlreadyRunning);
        }
        let inner = self.inner.clone();
        *task = Some(tokio::spawn(run_queue(inner)));
        Ok(())
    }

    /// Wake the idle consumer, for example after an external queue write.
    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }

    /// Stop claiming or recovering new decisions while a dependent model pass
    /// runs. Any in-progress claim step finishes first, and active execution is
    /// left to finish rather than interrupted. Each call must be paired with
    /// `resume_claims`, so overlapping guards cannot release each other's pause.
    pub async fn pause_claims(&self) {
        let _gate = self.inner.claim_gate.lock().await;
        self.inner.pause_depth.fetch_add(1, Ordering::SeqCst);
    }

    /// Release one pause and wake an idle consumer when no pauses remain. An
    /// unmatched release is ignored rather than resuming another guard's pause.
    pub fn resume_claims(&self) {
        if let Ok(previous) =
            self.inner
                .pause_depth
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |depth| {
                    depth.checked_sub(1)
                })
            && previous == 1
        {
            self.inner.resume.notify_one();
            self.inner.wake.notify_one();
        }
    }

    /// Whether a claimed decision is currently executing.
    pub fn is_executing(&self) -> bool {
        self.inner.executing.load(Ordering::SeqCst)
    }

    /// Enqueue through the durable queue and wake this consumer immediately.
    pub async fn enqueue(
        &self,
        item: &EnqueueSpeakerDecision,
    ) -> Result<EnqueueSpeakerDecisionOutcome, PersistenceError> {
        let outcome = self.inner.store.enqueue_speaker_decision(item).await?;
        self.wake();
        Ok(outcome)
    }

    /// Subscribe to coalescing-free progress and settlement notifications.
    pub fn subscribe(&self) -> broadcast::Receiver<SpeakerDecisionQueueRunnerEvent> {
        self.inner.events.subscribe()
    }

    /// Stop claiming new decisions and wait for the current one to settle.
    pub async fn shutdown(&self) -> Result<(), SpeakerDecisionQueueRunnerError> {
        self.inner.stopped.store(true, Ordering::Release);
        self.inner.stop_signal.notify_one();
        self.inner.wake.notify_one();
        let task = self
            .task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(task) = task {
            task.await
                .map_err(|error| SpeakerDecisionQueueRunnerError::Task(error.to_string()))?;
        }
        Ok(())
    }
}

enum ClaimStep {
    Stopped,
    Paused,
    Retry,
    Empty,
    Ready(Box<SpeakerDecisionQueueEntry>, String),
}

async fn claim_step<E>(inner: &Arc<RunnerInner<E>>, idle: &mut bool) -> ClaimStep
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>
        + SpeakerDecisionQueueStore<E::Unit>
        + SpeakerDecisionQueueQueries
        + SpeakerDecisionQueueWrites
        + RematchHistoryQueries
        + RematchHistoryStore<E::Unit>
        + 'static,
{
    let _gate = inner.claim_gate.lock().await;
    if inner.stopped.load(Ordering::Acquire) {
        return ClaimStep::Stopped;
    }
    if inner.pause_depth.load(Ordering::Acquire) > 0 {
        return ClaimStep::Paused;
    }
    let now = Utc::now();
    match inner
        .store
        .recover_claimed_speaker_decisions(&stamp(now))
        .await
    {
        Ok(count) if count > 0 => {
            *idle = false;
            let _ = inner
                .events
                .send(SpeakerDecisionQueueRunnerEvent::Recovered { count });
        }
        Ok(_) => {}
        Err(error) => {
            let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Error {
                message: error.to_string(),
            });
            return ClaimStep::Retry;
        }
    }
    if inner.stopped.load(Ordering::Acquire) {
        return ClaimStep::Stopped;
    }
    let claimed_at = Utc::now();
    let Some(expires_at) = claimed_at.checked_add_signed(inner.claim_duration) else {
        let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Error {
            message: "claim expiry timestamp overflowed".into(),
        });
        return ClaimStep::Retry;
    };
    match inner
        .store
        .claim_next_speaker_decision(&inner.config.owner, &stamp(claimed_at), &stamp(expires_at))
        .await
    {
        Ok(Some(entry)) => {
            let Some(token) = entry.claim.as_ref().map(|claim| claim.token.clone()) else {
                let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Error {
                    message: "claimed speaker decision is missing its claim token".into(),
                });
                return ClaimStep::Retry;
            };
            *idle = false;
            inner.executing.store(true, Ordering::SeqCst);
            let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Claimed {
                decision_id: entry.id.clone(),
                recording_id: entry.recording_id.clone(),
                attempt: entry.attempts,
            });
            ClaimStep::Ready(Box::new(entry), token)
        }
        Ok(None) => ClaimStep::Empty,
        Err(error) => {
            let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Error {
                message: error.to_string(),
            });
            ClaimStep::Retry
        }
    }
}

async fn run_queue<E>(inner: Arc<RunnerInner<E>>)
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>
        + SpeakerDecisionQueueStore<E::Unit>
        + SpeakerDecisionQueueQueries
        + SpeakerDecisionQueueWrites
        + RematchHistoryQueries
        + RematchHistoryStore<E::Unit>
        + 'static,
{
    let mut idle = false;
    loop {
        if inner.stopped.load(Ordering::Acquire) {
            break;
        }
        if inner.pause_depth.load(Ordering::Acquire) > 0 {
            wait_until_resumed(&inner).await;
            continue;
        }
        match claim_step(&inner, &mut idle).await {
            ClaimStep::Stopped => break,
            ClaimStep::Paused => {
                wait_until_resumed(&inner).await;
                continue;
            }
            ClaimStep::Retry => {
                wait_for_work(&inner, Some(Duration::from_secs(1))).await;
                continue;
            }
            ClaimStep::Empty => {}
            ClaimStep::Ready(entry, token) => {
                let entry = *entry;
                let result = execute_with_renewal(&inner, &entry.id, &token).await;
                inner.executing.store(false, Ordering::SeqCst);
                match result {
                    Ok(outcome) => {
                        let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Settled {
                            decision_id: entry.id,
                            recording_id: entry.recording_id,
                            outcome,
                        });
                    }
                    Err(error) => {
                        if matches!(error, ExecuteSpeakerDecisionError::UnsupportedDecision) {
                            let settlement = SettleSpeakerDecisionInput {
                                id: entry.id.clone(),
                                claim_token: token,
                                settled_at: stamp(Utc::now()),
                                outcome: SpeakerDecisionSettlement::Failed {
                                    reason: "This queued decision cannot be executed.".into(),
                                },
                            };
                            if let Err(settle_error) =
                                inner.store.settle_speaker_decision(&settlement).await
                            {
                                let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Error {
                                    message: settle_error.to_string(),
                                });
                            }
                        }
                        let _ =
                            inner
                                .events
                                .send(SpeakerDecisionQueueRunnerEvent::ExecutionError {
                                    decision_id: entry.id,
                                    recording_id: entry.recording_id,
                                    message: error.to_string(),
                                });
                    }
                }
                continue;
            }
        }
        if inner.stopped.load(Ordering::Acquire) {
            break;
        }
        let next = match inner.store.speaker_decision_next_claim_expiry().await {
            Ok(next) => next,
            Err(error) => {
                let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Error {
                    message: error.to_string(),
                });
                wait_for_work(&inner, Some(Duration::from_secs(1))).await;
                continue;
            }
        };
        if !idle {
            idle = true;
            let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Idle);
        }
        match next {
            Some(value) => match parse_stamp(&value) {
                Some(expiry) => {
                    let delay = expiry
                        .signed_duration_since(Utc::now())
                        .to_std()
                        .unwrap_or_default();
                    let delay = if delay.is_zero() {
                        Duration::from_millis(5)
                    } else {
                        delay
                    };
                    wait_for_work(&inner, Some(delay)).await;
                }
                None => {
                    let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Error {
                        message: format!("invalid claim expiry timestamp: {value}"),
                    });
                    wait_for_work(&inner, Some(Duration::from_secs(1))).await;
                }
            },
            None => wait_for_work(&inner, None).await,
        }
    }
    let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Stopped);
}

async fn wait_until_resumed<E>(inner: &RunnerInner<E>) {
    loop {
        if inner.stopped.load(Ordering::Acquire) || inner.pause_depth.load(Ordering::Acquire) == 0 {
            return;
        }
        tokio::select! {
            _ = inner.resume.notified() => {}
            _ = inner.stop_signal.notified() => return,
        }
    }
}

async fn execute_with_renewal<E>(
    inner: &Arc<RunnerInner<E>>,
    decision_id: &str,
    claim_token: &str,
) -> Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError>
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>
        + SpeakerDecisionQueueStore<E::Unit>
        + SpeakerDecisionQueueQueries
        + SpeakerDecisionQueueWrites
        + RematchHistoryQueries
        + RematchHistoryStore<E::Unit>
        + 'static,
{
    let executor = inner.executor.clone();
    let input = ExecuteSpeakerDecisionInput {
        decision_id: decision_id.into(),
        claim_token: claim_token.into(),
    };
    let mut execution = Box::pin(async move { executor.execute_claimed(input).await });
    let renewal = renew_claims(inner, decision_id, claim_token);
    tokio::pin!(renewal);
    tokio::select! {
        result = &mut execution => result,
        _ = &mut renewal => execution.await,
    }
}

async fn renew_claims<E>(inner: &Arc<RunnerInner<E>>, decision_id: &str, claim_token: &str)
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>
        + SpeakerDecisionQueueStore<E::Unit>
        + SpeakerDecisionQueueQueries
        + SpeakerDecisionQueueWrites
        + RematchHistoryQueries
        + RematchHistoryStore<E::Unit>
        + 'static,
{
    let mut renewal = tokio::time::interval(inner.config.renew_every);
    renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    renewal.tick().await;
    loop {
        renewal.tick().await;
        let Some(expires_at) = Utc::now()
            .checked_add_signed(inner.claim_duration)
            .map(stamp)
        else {
            let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Error {
                message: "claim renewal timestamp overflowed".into(),
            });
            continue;
        };
        match inner
            .store
            .renew_speaker_decision_claim(decision_id, claim_token, &expires_at)
            .await
        {
            Ok(true) => {
                let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Renewed {
                    decision_id: decision_id.into(),
                    expires_at,
                });
            }
            Ok(false) => return,
            Err(error) => {
                let _ = inner.events.send(SpeakerDecisionQueueRunnerEvent::Error {
                    message: error.to_string(),
                });
            }
        }
    }
}

async fn wait_for_work<E>(inner: &RunnerInner<E>, deadline: Option<Duration>) {
    if inner.stopped.load(Ordering::Acquire) {
        return;
    }
    match deadline {
        Some(duration) => {
            tokio::select! {
                _ = tokio::time::sleep(duration) => {}
                _ = inner.wake.notified() => {}
                _ = inner.stop_signal.notified() => {}
            }
        }
        None => {
            tokio::select! {
                _ = inner.wake.notified() => {}
                _ = inner.stop_signal.notified() => {}
            }
        }
    }
}

fn duration_overflows_now(claim: ChronoDuration, renew: ChronoDuration) -> bool {
    let now = Utc::now();
    let Some(first) = now.checked_add_signed(claim) else {
        return true;
    };
    now.checked_add_signed(renew).is_none() || first.checked_add_signed(claim).is_none()
}

fn stamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn parse_stamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}
