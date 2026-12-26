//! Which work gets the single model lease next. Dictation claims priority with a
//! lock file in the data root, so every process using that root sees the claim and
//! the operating system releases it if the holder dies.
use crate::models::{ModelFiles, ModelLease};
use async_trait::async_trait;
use parakeet_application::{
    CapabilityError,
    processing_control::{ModelPriority, ProcessingControl},
    reservation::{EngineReservation, ReservationGuard},
};
use std::{
    collections::VecDeque,
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

const POLL: Duration = Duration::from_millis(50);
const RECORDED_CALLS: usize = 256;

/// A reservation that engine work can observe.
pub trait PriorityReservation: EngineReservation {
    /// Whether dictation in any process currently claims the engine.
    fn held(&self) -> bool;
    /// The local adapter's record; other adapters keep none.
    fn recorded_calls(&self) -> Option<Vec<ReservationCall>> {
        None
    }
}

/// Claims are shared locks, so two dictations may claim at once.
struct FileReservation {
    path: PathBuf,
}
struct FileClaim(File);
impl ReservationGuard for FileClaim {}
impl Drop for FileClaim {
    fn drop(&mut self) {
        // A spawning child can hold the descriptor briefly; unlock explicitly.
        let _ = fs2::FileExt::unlock(&self.0);
    }
}
fn open(path: &Path, create: bool) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}
#[async_trait]
impl EngineReservation for FileReservation {
    async fn reserve(&self) -> Result<Box<dyn ReservationGuard>, CapabilityError> {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            if let Some(root) = path.parent() {
                std::fs::create_dir_all(root).map_err(CapabilityError::new)?;
            }
            let file = open(&path, true).map_err(CapabilityError::new)?;
            // Only a momentary `held` probe can make this wait.
            fs2::FileExt::lock_shared(&file).map_err(CapabilityError::new)?;
            Ok(Box::new(FileClaim(file)) as Box<dyn ReservationGuard>)
        })
        .await
        .map_err(CapabilityError::new)?
    }
}
impl PriorityReservation for FileReservation {
    fn held(&self) -> bool {
        // An unreadable claim gives no priority; it must not stall meeting work.
        let Ok(file) = open(&self.path, false) else {
            return false;
        };
        // Observers take turns, or one probe's lock would look like a claim to another.
        let Ok(turn) = open(&self.path.with_extension("observe.lock"), true) else {
            return false;
        };
        if fs2::FileExt::lock_exclusive(&turn).is_err() {
            return false;
        }
        let _turn = FileClaim(turn);
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => {
                let _ = fs2::FileExt::unlock(&file);
                false
            }
            Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReservationCall {
    Reserved,
    ReserveFailed,
    Released,
}
type Record = Arc<Mutex<VecDeque<ReservationCall>>>;
fn record(calls: &Record, call: ReservationCall) {
    let mut calls = calls.lock().unwrap_or_else(|e| e.into_inner());
    if calls.len() == RECORDED_CALLS {
        calls.pop_front();
    }
    calls.push_back(call);
}
/// The same lock file as the real adapter, plus a bounded record of calls.
struct LocalReservation {
    file: FileReservation,
    calls: Record,
}
struct RecordedClaim {
    _claim: Box<dyn ReservationGuard>,
    calls: Record,
}
impl ReservationGuard for RecordedClaim {}
impl Drop for RecordedClaim {
    fn drop(&mut self) {
        record(&self.calls, ReservationCall::Released);
    }
}
#[async_trait]
impl EngineReservation for LocalReservation {
    async fn reserve(&self) -> Result<Box<dyn ReservationGuard>, CapabilityError> {
        match self.file.reserve().await {
            Ok(claim) => {
                record(&self.calls, ReservationCall::Reserved);
                Ok(Box::new(RecordedClaim {
                    _claim: claim,
                    calls: self.calls.clone(),
                }))
            }
            Err(error) => {
                record(&self.calls, ReservationCall::ReserveFailed);
                Err(error)
            }
        }
    }
}
impl PriorityReservation for LocalReservation {
    fn held(&self) -> bool {
        self.file.held()
    }
    fn recorded_calls(&self) -> Option<Vec<ReservationCall>> {
        let calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        Some(calls.iter().copied().collect())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReservationOperation {
    Reserve,
}
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Faults {
    seed: u64,
    latency: Duration,
    reserve_failure_rate: f64,
}
impl Faults {
    /// `seed=7,latency_ms=20,reserve=0.5`
    fn parse(value: &str) -> Option<Self> {
        let mut faults = Self::default();
        for part in value.split(',') {
            let (name, value) = part.split_once('=')?;
            match name {
                "seed" => faults.seed = value.parse().ok()?,
                "latency_ms" => {
                    faults.latency = Duration::from_millis(value.parse().ok()?);
                }
                "reserve" => {
                    faults.reserve_failure_rate =
                        value.parse().ok().filter(|r| (0.0..=1.0).contains(r))?;
                }
                _ => return None,
            }
        }
        Some(faults)
    }
    fn failure_rate(&self, operation: ReservationOperation) -> f64 {
        match operation {
            ReservationOperation::Reserve => self.reserve_failure_rate,
        }
    }
}
struct FaultyReservation {
    inner: Arc<dyn PriorityReservation>,
    faults: Faults,
    random: Mutex<u64>,
}
impl FaultyReservation {
    async fn inject(&self, operation: ReservationOperation) -> Result<(), CapabilityError> {
        tokio::time::sleep(self.faults.latency).await;
        // splitmix64: repeatable from the seed without a dependency.
        let mut value = {
            let mut state = self.random.lock().unwrap_or_else(|e| e.into_inner());
            *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            *state
        };
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        value ^= value >> 31;
        let sample = (value >> 11) as f64 / (1u64 << 53) as f64;
        if sample < self.faults.failure_rate(operation) {
            return Err(CapabilityError::message(format!(
                "simulated {operation:?} failure"
            )));
        }
        Ok(())
    }
}
#[async_trait]
impl EngineReservation for FaultyReservation {
    async fn reserve(&self) -> Result<Box<dyn ReservationGuard>, CapabilityError> {
        self.inject(ReservationOperation::Reserve).await?;
        self.inner.reserve().await
    }
}
impl PriorityReservation for FaultyReservation {
    fn held(&self) -> bool {
        self.inner.held()
    }
    fn recorded_calls(&self) -> Option<Vec<ReservationCall>> {
        self.inner.recorded_calls()
    }
}

pub const ADAPTER_SETTING: &str = "PARAKEET_RESERVATION";
pub const FAULTS_SETTING: &str = "PARAKEET_RESERVATION_FAULTS";
/// Names every refused setting. Values are never repeated.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ReservationSettingsError(String);
/// The one composition choice for CLI and desktop. Debug builds default to the
/// local adapter and release builds to the real one; both arbitrate through the
/// same file under `data_root`.
pub fn select_reservation(
    adapter: Option<&str>,
    faults: Option<&str>,
    release: bool,
    data_root: &Path,
) -> Result<Arc<dyn PriorityReservation>, ReservationSettingsError> {
    let mut problems = vec![];
    let local = match adapter {
        None => !release,
        Some("real") => false,
        Some("local") if !release => true,
        Some("local") => {
            problems.push((
                ADAPTER_SETTING,
                "the local adapter is refused in release builds",
            ));
            false
        }
        Some(_) => {
            problems.push((ADAPTER_SETTING, "expected real or local"));
            false
        }
    };
    let faults = match faults {
        None => None,
        Some(_) if release => {
            problems.push((
                FAULTS_SETTING,
                "fault injection is refused in release builds",
            ));
            None
        }
        Some(value) => {
            let parsed = Faults::parse(value);
            if parsed.is_none() {
                problems.push((
                    FAULTS_SETTING,
                    "expected seed=<integer>,latency_ms=<integer>,reserve=<rate 0 to 1>",
                ));
            }
            parsed
        }
    };
    if !problems.is_empty() {
        let named = problems.iter().map(|(name, why)| format!("{name}: {why}"));
        return Err(ReservationSettingsError(
            named.collect::<Vec<_>>().join("; "),
        ));
    }
    let file = FileReservation {
        path: data_root.join("dictation-priority.lock"),
    };
    let selected: Arc<dyn PriorityReservation> = if local {
        Arc::new(LocalReservation {
            file,
            calls: Record::default(),
        })
    } else {
        Arc::new(file)
    };
    Ok(match faults {
        None => selected,
        Some(faults) => Arc::new(FaultyReservation {
            inner: selected,
            faults,
            random: Mutex::new(faults.seed),
        }),
    })
}

/// One engine run's hold on the model lease. Blocking; use from a worker thread.
pub struct ModelTurn {
    models: Arc<ModelFiles>,
    reservation: Arc<dyn PriorityReservation>,
    control: ProcessingControl,
    lease: Option<ModelLease>,
}
impl ModelTurn {
    /// Standalone work fails busy. Dictation waits. Meeting work waits for
    /// dictation, and fails busy if anything else holds the lease.
    pub fn take(
        models: Arc<ModelFiles>,
        reservation: Arc<dyn PriorityReservation>,
        control: ProcessingControl,
    ) -> Result<Self, CapabilityError> {
        let mut turn = Self {
            models,
            reservation,
            control,
            lease: None,
        };
        match turn.control.priority() {
            ModelPriority::Standalone => turn.lease = Some(turn.models.acquire()?),
            ModelPriority::Foreground => turn.wait()?,
            ModelPriority::Background => {
                let mut refused = false;
                while turn.lease.is_none() {
                    turn.control.check()?;
                    if turn.dictation_waiting() {
                        refused = false;
                        std::thread::sleep(POLL);
                        continue;
                    }
                    let lease = turn.models.try_acquire()?;
                    if turn.dictation_waiting() {
                        continue;
                    }
                    // A second refusal: dictation may have finished between the
                    // first one and the check above.
                    if lease.is_none() && refused {
                        return Err(ModelFiles::busy());
                    }
                    refused = lease.is_none();
                    turn.lease = lease;
                }
            }
        }
        Ok(turn)
    }
    /// True when this is meeting work and dictation claims the engine.
    pub fn dictation_waiting(&self) -> bool {
        self.control.priority() == ModelPriority::Background && self.reservation.held()
    }
    /// At a safe point: if dictation is waiting, gives up the lease, waits to get
    /// it back and checks that the model is the one given up.
    pub fn yield_to_dictation(
        &mut self,
        identity: impl Fn() -> Result<String, CapabilityError>,
    ) -> Result<bool, CapabilityError> {
        if !self.dictation_waiting() {
            return Ok(false);
        }
        let before = identity()?;
        self.lease = None;
        self.wait()?;
        if identity()? != before {
            return Err(CapabilityError::message(
                "model changed while waiting for dictation; refusing to continue",
            ));
        }
        Ok(true)
    }
    /// Prepares what the next inference call needs. A dictation that claims the
    /// engine meanwhile goes first: the prepared value (and so any cache guard)
    /// is dropped, and `prepare` runs again after the yield.
    pub fn prepare<R>(
        &mut self,
        identity: impl Fn() -> Result<String, CapabilityError>,
        mut prepare: impl FnMut() -> Result<R, CapabilityError>,
    ) -> Result<R, CapabilityError> {
        loop {
            self.yield_to_dictation(&identity)?;
            self.control.check()?;
            let ready = prepare()?;
            if !self.dictation_waiting() {
                return Ok(ready);
            }
        }
    }
    /// One engine step. Dictation goes before decoding and again before the
    /// inference that follows; what was decoded is kept across the second yield.
    pub fn decode_then_prepare<S, R>(
        &mut self,
        identity: impl Fn() -> Result<String, CapabilityError>,
        decode: impl FnOnce() -> Result<S, CapabilityError>,
        prepare: impl FnMut() -> Result<R, CapabilityError>,
    ) -> Result<(S, R), CapabilityError> {
        self.yield_to_dictation(&identity)?;
        self.control.check()?;
        let decoded = decode()?;
        Ok((decoded, self.prepare(identity, prepare)?))
    }
    fn wait(&mut self) -> Result<(), CapabilityError> {
        let mut waited = false;
        loop {
            self.control.check()?;
            let lease = if self.dictation_waiting() {
                None
            } else {
                self.models
                    .try_acquire()?
                    .filter(|_| !self.dictation_waiting())
            };
            // Only a wait can be abandoned; work that has the engine finishes.
            // Read after the attempt, so abandoning before the owner releases
            // the engine is always seen.
            if (waited || lease.is_none()) && self.control.wait_abandoned() {
                // Settles the run as interrupted rather than failed.
                self.control.request_cancellation();
                continue;
            }
            if lease.is_some() {
                self.lease = lease;
                return Ok(());
            }
            waited = true;
            std::thread::sleep(POLL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn models(root: &Path) -> Arc<ModelFiles> {
        Arc::new(ModelFiles::new(root.join("models")))
    }
    fn default(root: &Path) -> Arc<dyn PriorityReservation> {
        select_reservation(None, None, false, root).unwrap()
    }
    fn background() -> ProcessingControl {
        ProcessingControl::with_priority(ModelPriority::Background)
    }
    const SOON: Duration = Duration::from_millis(300);
    const LIMIT: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn independent_handles_share_the_claim_until_the_last_one_drops() {
        let temp = tempfile::tempdir().unwrap();
        let (one, two) = (default(temp.path()), default(temp.path()));
        assert!(!two.held());
        let first = one.reserve().await.unwrap();
        let second = two.reserve().await.unwrap();
        assert!(two.held());
        drop(first);
        assert!(one.held());
        drop(second);
        assert!(!one.held());
    }

    #[tokio::test]
    async fn meeting_work_yields_to_a_claim_and_returns_after_dictation() {
        let temp = tempfile::tempdir().unwrap();
        let (models, mine, theirs) = (
            models(temp.path()),
            default(temp.path()),
            default(temp.path()),
        );
        let mut meeting = ModelTurn::take(models.clone(), mine, background()).unwrap();
        assert!(!meeting.yield_to_dictation(|| unreachable!()).unwrap());
        let claim = theirs.reserve().await.unwrap();
        let (returned, meeting_returned) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            returned
                .send(meeting.yield_to_dictation(|| Ok("same".into())).unwrap())
                .unwrap();
        });
        let dictation = ModelTurn::take(
            models.clone(),
            theirs,
            ProcessingControl::with_priority(ModelPriority::Foreground),
        )
        .unwrap();
        assert!(meeting_returned.recv_timeout(SOON).is_err());
        drop(dictation);
        // Still claimed: transcription has not ended.
        assert!(meeting_returned.recv_timeout(SOON).is_err());
        drop(claim);
        assert!(meeting_returned.recv_timeout(LIMIT).unwrap());
        worker.join().unwrap();
    }

    #[test]
    fn only_dictation_makes_other_work_wait_for_a_busy_model() {
        let temp = tempfile::tempdir().unwrap();
        let models = models(temp.path());
        let held = models.acquire().unwrap();
        for control in [ProcessingControl::default(), background()] {
            assert!(ModelTurn::take(models.clone(), default(temp.path()), control).is_err());
        }
        let (done, finished) = mpsc::channel();
        let (worker_models, reservation) = (models.clone(), default(temp.path()));
        std::thread::spawn(move || {
            let turn = ModelTurn::take(
                worker_models,
                reservation,
                ProcessingControl::with_priority(ModelPriority::Foreground),
            );
            done.send(turn.is_ok()).unwrap();
        });
        assert!(finished.recv_timeout(SOON).is_err());
        drop(held);
        assert!(finished.recv_timeout(LIMIT).unwrap());
    }

    #[tokio::test]
    async fn waiting_ends_on_cancellation_or_abandonment() {
        let temp = tempfile::tempdir().unwrap();
        let models = models(temp.path());
        let _claim = default(temp.path()).reserve().await.unwrap();
        let _held = models.acquire().unwrap();
        for (control, end) in [
            (
                background(),
                ProcessingControl::request_cancellation as fn(&ProcessingControl),
            ),
            (
                ProcessingControl::with_priority(ModelPriority::Foreground),
                ProcessingControl::abandon_wait,
            ),
        ] {
            let (done, finished) = mpsc::channel();
            let (models, reservation, waiting) =
                (models.clone(), default(temp.path()), control.clone());
            std::thread::spawn(move || {
                done.send(ModelTurn::take(models, reservation, waiting).is_err())
                    .unwrap();
            });
            assert!(finished.recv_timeout(SOON).is_err());
            end(&control);
            assert!(finished.recv_timeout(LIMIT).unwrap());
            assert!(control.is_cancelled());
        }
    }

    #[test]
    fn an_abandoned_waiter_does_not_take_an_engine_released_afterwards() {
        let temp = tempfile::tempdir().unwrap();
        let models = models(temp.path());
        let held = models.acquire().unwrap();
        let control = ProcessingControl::with_priority(ModelPriority::Foreground);
        let (worker_models, reservation) = (models.clone(), default(temp.path()));
        let worker_control = control.clone();
        let worker = std::thread::spawn(move || {
            ModelTurn::take(worker_models, reservation, worker_control).is_err()
        });
        std::thread::sleep(SOON);
        control.abandon_wait();
        drop(held);
        assert!(worker.join().unwrap());
        assert!(control.check().is_err());
    }

    #[test]
    fn abandoning_the_wait_leaves_work_that_has_the_engine_to_finish() {
        let temp = tempfile::tempdir().unwrap();
        let control = ProcessingControl::with_priority(ModelPriority::Foreground);
        // Abandoned before asking, but the engine is free, so there is no wait to stop.
        control.abandon_wait();
        let mut turn =
            ModelTurn::take(models(temp.path()), default(temp.path()), control.clone()).unwrap();
        for _chunk in 0..2 {
            turn.decode_then_prepare(|| Ok("same".into()), || Ok(()), || Ok(()))
                .unwrap();
        }
        assert!(!control.is_cancelled());
    }

    #[tokio::test]
    async fn observers_do_not_see_each_other_as_a_claim() {
        let temp = tempfile::tempdir().unwrap();
        drop(default(temp.path()).reserve().await.unwrap());
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let observers = [false, true].map(|release| {
            let observer = select_reservation(None, None, release, temp.path()).unwrap();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                (0..10_000).filter(|_| observer.held()).count()
            })
        });
        assert_eq!(observers.map(|o| o.join().unwrap()), [0, 0]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dictation_claimed_during_a_decode_goes_before_inference_without_decoding_again() {
        let temp = tempfile::tempdir().unwrap();
        let models = models(temp.path());
        let mut turn = ModelTurn::take(models.clone(), default(temp.path()), background()).unwrap();
        let reservation = default(temp.path());
        let log = Arc::new(Mutex::new(vec![]));
        let mut dictation = None;
        let runtime = tokio::runtime::Handle::current();
        tokio::task::block_in_place(|| {
            turn.decode_then_prepare(
                || Ok("same".into()),
                || {
                    log.lock().unwrap().push("decode");
                    let claim = runtime.block_on(reservation.reserve())?;
                    let (models, log) = (models.clone(), log.clone());
                    dictation = Some(std::thread::spawn(move || {
                        let _claim = claim;
                        let _lease = loop {
                            match models.acquire() {
                                Ok(lease) => break lease,
                                Err(_) => std::thread::sleep(POLL),
                            }
                        };
                        log.lock().unwrap().push("dictation");
                    }));
                    Ok(())
                },
                || {
                    log.lock().unwrap().push("prepare");
                    Ok(())
                },
            )
        })
        .unwrap();
        drop(turn);
        dictation.unwrap().join().unwrap();
        assert_eq!(*log.lock().unwrap(), ["decode", "dictation", "prepare"]);
    }

    #[tokio::test]
    async fn a_model_changed_while_yielded_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let models = models(temp.path());
        let mut turn = ModelTurn::take(models.clone(), default(temp.path()), background()).unwrap();
        let claim = default(temp.path()).reserve().await.unwrap();
        let version = Arc::new(Mutex::new("one"));
        let changed = version.clone();
        let dictation = std::thread::spawn(move || {
            while models.acquire().is_err() {
                std::thread::sleep(POLL);
            }
            *changed.lock().unwrap() = "two";
            drop(claim);
        });
        let result = turn.yield_to_dictation(|| Ok(version.lock().unwrap().to_string()));
        assert!(result.unwrap_err().to_string().contains("model changed"));
        dictation.join().unwrap();
    }

    #[tokio::test]
    async fn the_local_adapter_keeps_a_bounded_record() {
        let temp = tempfile::tempdir().unwrap();
        let local = default(temp.path());
        drop(local.reserve().await.unwrap());
        assert_eq!(
            local.recorded_calls().unwrap(),
            [ReservationCall::Reserved, ReservationCall::Released]
        );
        for _ in 0..RECORDED_CALLS {
            drop(local.reserve().await.unwrap());
        }
        assert_eq!(local.recorded_calls().unwrap().len(), RECORDED_CALLS);
    }

    #[tokio::test]
    async fn selection_defaults_and_release_refusals() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let local = default(root);
        assert!(local.recorded_calls().is_some());
        let real = select_reservation(None, None, true, root).unwrap();
        assert!(real.recorded_calls().is_none());
        // The defaults of both builds see each other's claims.
        let claim = real.reserve().await.unwrap();
        assert!(local.held());
        drop(claim);
        let refused = select_reservation(Some("local"), Some("reserve=1"), true, root)
            .err()
            .unwrap()
            .to_string();
        assert!(refused.contains(ADAPTER_SETTING) && refused.contains(FAULTS_SETTING));
        for (adapter, faults) in [(Some("memory"), None), (None, Some("reserve=2"))] {
            assert!(select_reservation(adapter, faults, false, root).is_err());
        }
    }

    #[tokio::test]
    async fn seeded_faults_repeat_and_never_reach_the_adapter_when_they_fire() {
        let temp = tempfile::tempdir().unwrap();
        let outcomes = || async {
            let faulty = select_reservation(
                None,
                Some("seed=7,latency_ms=1,reserve=0.5"),
                false,
                temp.path(),
            )
            .unwrap();
            let mut outcomes = vec![];
            for _ in 0..32 {
                outcomes.push(faulty.reserve().await.is_ok());
            }
            let reached = faulty
                .recorded_calls()
                .unwrap()
                .iter()
                .filter(|call| **call == ReservationCall::Reserved)
                .count();
            assert_eq!(reached, outcomes.iter().filter(|ok| **ok).count());
            outcomes
        };
        let first = outcomes().await;
        assert!(first.contains(&true) && first.contains(&false));
        assert_eq!(first, outcomes().await);
    }
}
