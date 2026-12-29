use super::{
    owned_audio_review::{ready, review_service},
    *,
};
use parakeet_application::storage::content::removal::*;
use parakeet_infrastructure::{
    cleanup::StorageGate, models::ModelFiles, storage::LocalAudioRemovalLocking,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::{sync::Mutex, time::Duration};
use tokio::sync::{Semaphore, oneshot};

fn locking(library: &Library) -> LocalAudioRemovalLocking {
    LocalAudioRemovalLocking::new(library.root.clone(), library.database.clone())
}

pub(super) fn service(library: &Library) -> LockedAudioRemovalService<SqliteStore> {
    LockedAudioRemovalService::new(library.store.clone(), Arc::new(locking(library)))
}

pub(super) fn approval(plan: &AudioRemovalPlan) -> ApprovedAudioRemoval {
    ApprovedAudioRemoval {
        plan_id: plan.evidence.id.clone(),
        reviewed_digest: plan.digest.clone(),
    }
}

pub(super) async fn review(library: &Library, seed: &Seed) -> AudioRemovalPlan {
    ready(review_service(library).review(&seed.id, NOW).await.unwrap())
}

async fn with_no_effect(
    service: &LockedAudioRemovalService<SqliteStore>,
    plan: &AudioRemovalPlan,
) -> Result<(), RevalidateAudioRemovalError> {
    service.with_revalidated(approval(plan), |_| async {}).await
}

#[tokio::test]
async fn checked_transaction_and_guards_span_the_handoff_and_commit() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;

    let limited = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&library.database)
                .busy_timeout(Duration::from_millis(80)),
        )
        .await
        .unwrap();
    let store = Arc::new(SqliteStore::new(limited));
    let service = LockedAudioRemovalService::new(store.clone(), Arc::new(locking(&library)));
    let independent = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&library.database)
                .busy_timeout(Duration::from_millis(40)),
        )
        .await
        .unwrap();
    let inspect_activity = library.activity();
    let expected = plan.clone();
    let run_id = seed.run.clone();
    let file_path = seed.path.clone();
    let database = library.database.clone();
    let remaining_guard = tokio::time::timeout(
        Duration::from_secs(4),
        service.with_revalidated(approval(&plan), move |mut validated| async move {
            assert_eq!(validated.plan(), &expected);
            let exact = store
                .locked_audio_removal_snapshot(validated.unit(), &expected.evidence.id)
                .await
                .unwrap();
            assert_eq!(exact, (Some(expected.clone()), expected.evidence.revision));
            let blocked = sqlx::query(
                "UPDATE owned_audio_removal_plans SET cancelled_at_ms = 5 WHERE id = ?",
            )
            .bind(&expected.evidence.id)
            .execute(&independent)
            .await
            .unwrap_err();
            let sqlx::Error::Database(error) = blocked else {
                panic!("{blocked}")
            };
            assert_eq!(error.code().as_deref(), Some("5"));
            let lease = inspect_activity
                .observe_content_activity(
                    &[ContentActivitySubject {
                        recording_id: expected.evidence.recording_id.clone(),
                        processing_run_ids: vec![run_id],
                    }],
                    true,
                )
                .await
                .unwrap();
            assert_eq!(lease.storage, ContentActivityState::Active);
            assert_eq!(lease.playback, ContentActivityState::Active);
            assert_eq!(lease.models, ContentActivityState::Active);
            assert_eq!(
                lease.processing[&expected.evidence.recording_id],
                ContentActivityState::Active
            );
            assert!(file_path.is_file());
            let held_after_commit = validated.commit().await.unwrap();
            assert!(
                StorageGate::for_database(&database)
                    .unwrap()
                    .acquire(false)
                    .await
                    .is_err()
            );
            held_after_commit
        }),
    )
    .await
    .expect("a one-connection service must not acquire a nested pool connection")
    .unwrap();
    assert_eq!(remaining_guard.plan(), &plan);
    assert!(matches!(
        with_no_effect(&service, &plan).await,
        Err(RevalidateAudioRemovalError::Acquire(
            AcquireAudioRemovalLocksError::Busy(AudioRemovalLeaseKind::Storage)
        ))
    ));
    drop(remaining_guard);
    with_no_effect(&service, &plan).await.unwrap();
    assert_eq!(
        review_service(&library)
            .show(&plan.evidence.id)
            .await
            .unwrap(),
        plan
    );
    assert!(seed.path.is_file());
}

#[tokio::test]
async fn revalidation_rejects_real_lock_conflicts_and_releases_earlier_guards() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let service = service(&library);
    let gate = StorageGate::for_database(&library.database).unwrap();
    let read_gate = gate.acquire(false).await.unwrap();
    assert!(matches!(
        with_no_effect(&service, &plan).await,
        Err(RevalidateAudioRemovalError::Acquire(
            AcquireAudioRemovalLocksError::Busy(AudioRemovalLeaseKind::Storage)
        ))
    ));
    drop(read_gate);

    let playback = library.root.join("playback");
    fs::create_dir(&playback).unwrap();
    let read_audio = fs::File::create(playback.join(".source-use.lock")).unwrap();
    read_audio.lock_shared().unwrap();
    assert!(matches!(
        with_no_effect(&service, &plan).await,
        Err(RevalidateAudioRemovalError::Acquire(
            AcquireAudioRemovalLocksError::Busy(AudioRemovalLeaseKind::Playback)
        ))
    ));
    drop(read_audio);
    drop(gate.acquire(true).await.unwrap());

    let models = ModelFiles::new(library.root.join("models"));
    let load = models.acquire().unwrap();
    assert!(matches!(
        with_no_effect(&service, &plan).await,
        Err(RevalidateAudioRemovalError::Acquire(
            AcquireAudioRemovalLocksError::Busy(AudioRemovalLeaseKind::Models)
        ))
    ));
    drop(load);

    let runner = FileProcessingOwnership::for_database(&library.database).unwrap();
    let process = runner.try_acquire(&seed.run).await.unwrap().unwrap();
    assert!(matches!(with_no_effect(&service, &plan).await,
        Err(RevalidateAudioRemovalError::Acquire(AcquireAudioRemovalLocksError::Busy(AudioRemovalLeaseKind::Processing(id))))
        if id == seed.run
    ));
    drop(process);
    with_no_effect(&service, &plan).await.unwrap();
    let playback_marker = playback.join(".source-use.lock");
    fs::remove_file(&playback_marker).unwrap();
    symlink(library.database.as_path(), &playback_marker).unwrap();
    assert!(matches!(
        with_no_effect(&service, &plan).await,
        Err(RevalidateAudioRemovalError::Acquire(
            AcquireAudioRemovalLocksError::Unavailable(_)
        ))
    ));
    assert!(fs::symlink_metadata(&playback_marker).unwrap().is_symlink());
    drop(gate.acquire(true).await.unwrap());
}

#[tokio::test]
async fn exact_approval_scope_cancellation_and_replaced_targets_are_checked() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let service = service(&library);
    let mut bad = approval(&plan);
    bad.reviewed_digest = "0".repeat(64);
    assert!(matches!(
        service
            .with_revalidated(bad, |_| async { panic!("invalid approval") })
            .await,
        Err(RevalidateAudioRemovalError::DigestMismatch)
    ));
    let missing = ApprovedAudioRemoval {
        plan_id: uuid::Uuid::new_v4().to_string(),
        ..approval(&plan)
    };
    assert!(matches!(
        service
            .with_revalidated(missing, |_| async { panic!("unknown plan") })
            .await,
        Err(RevalidateAudioRemovalError::NotFound)
    ));

    let other_root = tempfile::tempdir().unwrap();
    let wrong = LockedAudioRemovalService::new(
        library.store.clone(),
        Arc::new(LocalAudioRemovalLocking::new(
            other_root.path().into(),
            library.database.clone(),
        )),
    );
    assert!(matches!(
        with_no_effect(&wrong, &plan).await,
        Err(RevalidateAudioRemovalError::Acquire(
            AcquireAudioRemovalLocksError::ScopeChanged
        ))
    ));
    assert!(!other_root.path().join("playback").exists());

    let other_library = Library::new().await;
    let related = other_library.seed(A, None, &TEXT).await;
    sqlx::query("INSERT INTO owned_audio_removal_plans(id, recording_id, evidence, digest) VALUES (?, ?, ?, ?)")
        .bind(&plan.evidence.id).bind(related.id)
        .bind(serde_json::to_string(&plan.evidence).unwrap()).bind(&plan.digest)
        .execute(&other_library.pool).await.unwrap();
    let wrong_store =
        LockedAudioRemovalService::new(other_library.store.clone(), Arc::new(locking(&library)));
    assert!(matches!(
        with_no_effect(&wrong_store, &plan).await,
        Err(RevalidateAudioRemovalError::ScopeChanged)
    ));

    let same_bytes = fs::read(&seed.path).unwrap();
    let modified = fs::metadata(&seed.path).unwrap().modified().unwrap();
    let replacement = seed.path.with_extension("replacement");
    fs::write(&replacement, &same_bytes).unwrap();
    fs::File::open(&replacement)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::rename(&replacement, &seed.path).unwrap();
    assert!(matches!(
        with_no_effect(&service, &plan).await,
        Err(RevalidateAudioRemovalError::Changed)
    ));
    let fresh = review(&library, &seed).await;
    review_service(&library)
        .cancel(&fresh.evidence.id, NOW)
        .await
        .unwrap();
    assert!(matches!(
        with_no_effect(&service, &fresh).await,
        Err(RevalidateAudioRemovalError::Cancelled)
    ));
    drop(
        StorageGate::for_database(&library.database)
            .unwrap()
            .acquire(true)
            .await
            .unwrap(),
    );
}

#[tokio::test]
async fn new_alias_and_enrollment_invalidate_reviews() {
    // Changing only the filesystem leaves SQLite's generation unchanged.
    // Locked global reference discovery still has to spot this alias.
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let unrelated = library.seed(B, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    fs::remove_file(&unrelated.path).unwrap();
    symlink(&seed.path, &unrelated.path).unwrap();
    let result = with_no_effect(&service(&library), &plan).await;
    assert!(
        matches!(result, Err(RevalidateAudioRemovalError::Blocked(report))
            if report.tracks[0].blockers.contains(&ContentPreviewBlocker::SharedAudio)
                && report.revision == plan.evidence.revision
        )
    );

    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let service = service(&library);
    library.seed(B, Some(&seed.path), &TEXT).await;
    assert!(matches!(
        with_no_effect(&service, &plan).await,
        Err(RevalidateAudioRemovalError::StaleRevision { .. })
    ));

    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    library.profile().await;
    library.enroll(&seed).await;
    assert!(matches!(
        with_no_effect(&self::service(&library), &plan).await,
        Err(RevalidateAudioRemovalError::StaleRevision { .. })
    ));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PausePoint {
    BeforeHashing,
    BeforeFinalMetadata,
    RecoveryPayload,
    RestoreSecond,
    AfterRestore,
    VerifyStaging,
}

struct BlockingObservation {
    point: Option<PausePoint>,
    cost: Option<Arc<RecoveryInspectionCost>>,
    locking: LocalAudioRemovalLocking,
    entered: Arc<Semaphore>,
    resume: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

struct BlockingAccess {
    point: Option<PausePoint>,
    cost: Option<Arc<RecoveryInspectionCost>>,
    actual: Arc<dyn HeldAudioRemovalLocks>,
    entered: Arc<Semaphore>,
    resume: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

#[async_trait::async_trait]
impl AudioRemovalLocking for BlockingObservation {
    async fn acquire_audio_removal(
        &self,
        scope: &OwnedAudioScope,
        sorted_run_ids: &[String],
    ) -> Result<Arc<dyn HeldAudioRemovalLocks>, AcquireAudioRemovalLocksError> {
        let actual = self
            .locking
            .acquire_audio_removal(scope, sorted_run_ids)
            .await?;
        if let Some(cost) = &self.cost {
            cost.acquisitions.fetch_add(1, Ordering::Relaxed);
        }
        Ok(Arc::new(BlockingAccess {
            point: self.point,
            cost: self.cost.clone(),
            actual,
            entered: self.entered.clone(),
            resume: Mutex::new(self.resume.lock().unwrap().take()),
        }))
    }
}

#[async_trait::async_trait]
impl ContentAudioInspection for BlockingAccess {
    async fn start_content_audio(
        &self,
        targets: Vec<ContentAudioLocator>,
        mode: ContentAudioInspectionMode,
    ) -> Result<Box<dyn ContentAudioScan>, CapabilityError> {
        self.pause_at(PausePoint::BeforeHashing).await;
        self.actual.start_content_audio(targets, mode).await
    }
}

impl BlockingAccess {
    async fn pause_at(&self, point: PausePoint) {
        if self.point != Some(point) {
            return;
        }
        let resume = self.resume.lock().unwrap().take().unwrap();
        let entered = self.entered.clone();
        // This simulated blocking stage intentionally holds no cloned locks.
        // The owned Application task must retain the guards until completion.
        tokio::task::spawn_blocking(move || {
            entered.add_permits(1);
            resume.recv_timeout(Duration::from_secs(5)).unwrap();
        })
        .await
        .unwrap();
    }
}

#[async_trait::async_trait]
impl HeldAudioRemovalLocks for BlockingAccess {
    fn scope(&self) -> &OwnedAudioScope {
        self.actual.scope()
    }
    fn processing_run_ids(&self) -> &[String] {
        self.actual.processing_run_ids()
    }
    async fn stage_audio(&self, target: AudioStagingTarget<'_>) -> Result<(), AudioStageFileError> {
        self.actual.stage_audio(target).await
    }
    async fn recover_audio_name(
        &self,
        target: AudioRecoveryFileTarget<'_>,
    ) -> Result<i128, CapabilityError> {
        let ordinal = target.ordinal();
        if target.action() == AudioRecoveryFileAction::VerifyStaging && ordinal == 0 {
            self.pause_at(PausePoint::VerifyStaging).await;
        }
        let restore = target.action() == AudioRecoveryFileAction::RestoreStaging;
        if restore && ordinal == 1 {
            self.pause_at(PausePoint::RestoreSecond).await;
        }
        let outcome = self.actual.recover_audio_name(target).await;
        if restore && ordinal == 0 && outcome.is_ok() {
            self.pause_at(PausePoint::AfterRestore).await;
        }
        outcome
    }

    async fn unlink_reviewed_payload(
        &self,
        access: AudioPayloadReleaseAccess<'_>,
    ) -> Result<(), CapabilityError> {
        self.actual.unlink_reviewed_payload(access).await
    }

    async fn verify_payload_release_names(
        &self,
        journal: &AudioRemovalJournal,
        ordinal: u32,
        staging: AudioReleaseStagingCheck,
    ) -> Result<AudioReleaseParents, CapabilityError> {
        self.actual
            .verify_payload_release_names(journal, ordinal, staging)
            .await
    }

    async fn inspect_recovery_payloads(
        &self,
        journal: &AudioRemovalJournal,
        locators: &[ContentAudioLocator],
    ) -> Result<AudioRecoveryPayloadObservation, CapabilityError> {
        self.pause_at(PausePoint::RecoveryPayload).await;
        let observed = self
            .actual
            .inspect_recovery_payloads(journal, locators)
            .await?;
        if let Some(cost) = &self.cost {
            cost.payload_passes.fetch_add(1, Ordering::Relaxed);
            for (seen, track) in observed.tracks.iter().zip(&journal.evidence.tracks) {
                for name in [&seen.original, &seen.staging] {
                    // The production adapter returns Verified only after
                    // streaming the entire file and checking its digest.
                    if matches!(name, AudioRecoveryName::Verified { .. }) {
                        cost.verified_hashes.fetch_add(1, Ordering::Relaxed);
                        cost.verified_bytes
                            .fetch_add(track.logical_bytes as usize, Ordering::Relaxed);
                    }
                }
            }
        }
        Ok(observed)
    }

    async fn inspect_recovery_references(
        &self,
        journal: &AudioRemovalJournal,
        references: Vec<ContentAudioReference>,
    ) -> Result<AudioRecoveryReferences, CapabilityError> {
        if let Some(cost) = &self.cost {
            cost.reference_batches.fetch_add(1, Ordering::Relaxed);
            cost.reference_rows
                .fetch_add(references.len(), Ordering::Relaxed);
        }
        self.actual
            .inspect_recovery_references(journal, references)
            .await
    }

    async fn verify_held_targets(
        &self,
        evidence: &AudioRemovalEvidence,
    ) -> Result<bool, CapabilityError> {
        self.pause_at(PausePoint::BeforeFinalMetadata).await;
        self.actual.verify_held_targets(evidence).await
    }
}

fn pause(
    library: &Library,
    point: PausePoint,
) -> (
    LockedAudioRemovalService<SqliteStore>,
    Arc<Semaphore>,
    std::sync::mpsc::Sender<()>,
) {
    let (adapter, entered, resume) = pause_adapter(library, point);
    (
        LockedAudioRemovalService::new(library.store.clone(), adapter),
        entered,
        resume,
    )
}

pub(super) fn pause_adapter(
    library: &Library,
    point: PausePoint,
) -> (
    Arc<dyn AudioRemovalLocking>,
    Arc<Semaphore>,
    std::sync::mpsc::Sender<()>,
) {
    let entered = Arc::new(Semaphore::new(0));
    let (resume, receiver) = std::sync::mpsc::channel();
    let adapter = BlockingObservation {
        point: Some(point),
        cost: None,
        locking: locking(library),
        entered: entered.clone(),
        resume: Mutex::new(Some(receiver)),
    };
    (Arc::new(adapter), entered, resume)
}

#[derive(Default)]
pub(super) struct RecoveryInspectionCost {
    pub acquisitions: AtomicUsize,
    pub payload_passes: AtomicUsize,
    pub verified_hashes: AtomicUsize,
    pub verified_bytes: AtomicUsize,
    pub reference_batches: AtomicUsize,
    pub reference_rows: AtomicUsize,
}

pub(super) fn count_recovery_inspections(
    library: &Library,
) -> (Arc<dyn AudioRemovalLocking>, Arc<RecoveryInspectionCost>) {
    let cost = Arc::new(RecoveryInspectionCost::default());
    let adapter = BlockingObservation {
        point: None,
        cost: Some(cost.clone()),
        locking: locking(library),
        entered: Arc::new(Semaphore::new(0)),
        resume: Mutex::new(None),
    };
    (Arc::new(adapter), cost)
}

pub(super) fn pause_recovery(
    library: &Library,
) -> (
    AudioRecoveryService,
    Arc<Semaphore>,
    std::sync::mpsc::Sender<()>,
) {
    let (adapter, entered, resume) = pause_adapter(library, PausePoint::RecoveryPayload);
    (
        AudioRecoveryService::new(library.store.clone(), adapter),
        entered,
        resume,
    )
}

pub(super) async fn wait_entered(entered: &Semaphore) {
    tokio::time::timeout(Duration::from_secs(3), entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
}

#[tokio::test]
async fn cancelled_or_stale_during_blocking_inspection_is_rejected_before_handoff() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let approved = approval(&plan);
    let (paused, entered, resume) = pause(&library, PausePoint::BeforeHashing);
    let driver = tokio::spawn(async move {
        paused
            .with_revalidated(approved, |_| async {
                panic!("cancelled plan reached handoff")
            })
            .await
    });
    wait_entered(&entered).await;
    // This writer completes while revalidation holds all file guards but not
    // a database writer. Cancellation does not advance policy/evidence.
    review_service(&library)
        .cancel(&plan.evidence.id, NOW + 1)
        .await
        .unwrap();
    resume.send(()).unwrap();
    assert!(matches!(
        driver.await.unwrap(),
        Err(RevalidateAudioRemovalError::Cancelled)
    ));

    let fresh = review(&library, &seed).await;
    let approved = approval(&fresh);
    let (paused, entered, resume) = pause(&library, PausePoint::BeforeHashing);
    let driver = tokio::spawn(async move {
        paused
            .with_revalidated(approved, |_| async { panic!("stale plan reached handoff") })
            .await
    });
    wait_entered(&entered).await;
    let settings = ContentRetentionService::new(library.store.clone(), library.store.clone());
    settings
        .save_policy(SaveContentRetentionPolicyInput {
            policy: ContentRetentionPolicy::default(),
            expected_revision: 0,
        })
        .await
        .unwrap();
    resume.send(()).unwrap();
    assert!(matches!(
        driver.await.unwrap(),
        Err(RevalidateAudioRemovalError::StaleRevision { .. })
    ));
    drop(
        StorageGate::for_database(&library.database)
            .unwrap()
            .acquire(true)
            .await
            .unwrap(),
    );
}

#[tokio::test]
async fn dropped_caller_does_not_release_guards_during_blocking_work() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let approved = approval(&plan);
    let (paused, entered, resume) = pause(&library, PausePoint::BeforeHashing);
    let (finished, done) = oneshot::channel();
    let caller = tokio::spawn(async move {
        paused
            .with_revalidated(approved, move |validated| async {
                drop(validated);
                finished.send(()).unwrap();
            })
            .await
    });
    wait_entered(&entered).await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let gate = StorageGate::for_database(&library.database).unwrap();
    assert!(gate.acquire(true).await.is_err());
    assert!(matches!(
        with_no_effect(&service(&library), &plan).await,
        Err(RevalidateAudioRemovalError::Acquire(
            AcquireAudioRemovalLocksError::Busy(AudioRemovalLeaseKind::Storage)
        ))
    ));
    resume.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), done)
        .await
        .unwrap()
        .unwrap();
    drop(gate.acquire(true).await.unwrap());
    assert!(seed.path.is_file());
}

#[tokio::test]
async fn changed_file_after_full_scan_fails_final_metadata_check() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let approved = approval(&plan);
    let (paused, entered, resume) = pause(&library, PausePoint::BeforeFinalMetadata);
    let driver = tokio::spawn(async move {
        paused
            .with_revalidated(approved, |_| async {
                panic!("changed path reached handoff")
            })
            .await
    });
    wait_entered(&entered).await;
    let bytes = fs::read(&seed.path).unwrap();
    let modified = fs::metadata(&seed.path).unwrap().modified().unwrap();
    let replacement = seed.path.with_extension("final-replacement");
    fs::write(&replacement, &bytes).unwrap();
    fs::File::open(&replacement)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::rename(&replacement, &seed.path).unwrap();
    resume.send(()).unwrap();
    assert!(matches!(
        driver.await.unwrap(),
        Err(RevalidateAudioRemovalError::Changed)
    ));
    assert_eq!(fs::read(seed.path).unwrap(), bytes);
    drop(
        StorageGate::for_database(&library.database)
            .unwrap()
            .acquire(true)
            .await
            .unwrap(),
    );
}
