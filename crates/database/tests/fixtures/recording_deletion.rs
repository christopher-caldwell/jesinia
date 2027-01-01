use super::{capture_source_inventory::captured_sidecars, exact_owned_files::gate, *};
use jesinia_application::{
    LibraryQueries,
    jobs::{ProcessingLease, ProcessingOwnership, ProcessingQueries},
    processing::RunWrites,
    recording_work::{
        RecordingWorkAccess, RecordingWorkError, RecordingWorkLease, RecordingWorkOwnership,
    },
    storage::content::{
        ContentRetentionQueries, ContentRetentionWrites,
        exact_files::*,
        inventory::{ContentInventoryScope, InventoryDependency},
        removal::{AudioRemovalJournal, OwnedAudioScopeInspection},
        removal_review::*,
    },
    transcripts::{
        TranscriptCandidateError, TranscriptCandidateQueries, TranscriptCandidateWrites,
        TranscriptSelectionQueries,
    },
};
use jesinia_infrastructure::{
    jobs::FileProcessingOwnership,
    recording_work::LocalRecordingWorkOwnership,
    storage::{LocalExactOwnedFileInspection, LocalStorageInspection},
};
use std::sync::atomic::{AtomicBool, AtomicUsize};

async fn deletion_service(library: &Library) -> RecordingDeletionService<SqliteStore> {
    let inspection = Arc::new(LocalExactOwnedFileInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    });
    deletion_service_with_inspection(library, inspection).await
}

async fn deletion_service_with_inspection<I>(
    library: &Library,
    inspection: Arc<I>,
) -> RecordingDeletionService<SqliteStore>
where
    I: ExactOwnedFileInspection + ContentRemovalReviewOwnership + 'static,
{
    let read = Arc::new(SqliteStore::new(
        open_read_only(&library.database).await.unwrap(),
    ));
    let removal = ContentRemovalReviewService::new(
        library.store.clone(),
        ContentRemovalReviewPlanner::new(read, inspection.clone()),
        inspection,
    );
    let processing: Arc<dyn ProcessingOwnership> =
        Arc::new(FileProcessingOwnership::for_database(&library.database).unwrap());
    RecordingDeletionService::new(removal, processing)
}

struct HandoffReplacement {
    inner: LocalExactOwnedFileInspection,
    path: PathBuf,
    replacement: Vec<u8>,
    replace_on_acquire: AtomicUsize,
    acquires: AtomicUsize,
}

struct HandoffReplacementAccess {
    inner: Box<dyn ExactOwnedFileAccess>,
    path: PathBuf,
    replacement: Vec<u8>,
    replace: bool,
    replaced: AtomicBool,
}

#[async_trait::async_trait]
impl RecordingWorkOwnership for HandoffReplacement {
    async fn try_acquire(
        &self,
        recording_id: &str,
        access: RecordingWorkAccess,
    ) -> Result<Option<Box<dyn RecordingWorkLease>>, RecordingWorkError> {
        self.inner.try_acquire(recording_id, access).await
    }
}

#[async_trait::async_trait]
impl ContentRemovalReviewOwnership for HandoffReplacement {
    async fn current_library(
        &self,
        library: &jesinia_application::storage::content::removal::OwnedAudioScope,
    ) -> Result<bool, ExactFileGuardError> {
        self.inner.current_library(library).await
    }

    async fn provision_storage_marker(
        &self,
        library: &jesinia_application::storage::content::removal::OwnedAudioScope,
    ) -> Result<(), ExactFileGuardError> {
        self.inner.provision_storage_marker(library).await
    }
}

#[async_trait::async_trait]
impl ExactOwnedFileInspection for HandoffReplacement {
    async fn acquire(
        &self,
        expected: &jesinia_application::storage::content::removal::OwnedAudioScope,
    ) -> Result<Box<dyn ExactOwnedFileAccess>, ExactFileGuardError> {
        let count = self.acquires.fetch_add(1, Ordering::SeqCst) + 1;
        let inner = self.inner.acquire(expected).await?;
        Ok(Box::new(HandoffReplacementAccess {
            inner,
            path: self.path.clone(),
            replacement: self.replacement.clone(),
            replace: count == self.replace_on_acquire.load(Ordering::SeqCst),
            replaced: AtomicBool::new(false),
        }))
    }
}

#[async_trait::async_trait]
impl ExactOwnedFileAccess for HandoffReplacementAccess {
    async fn capture(
        &self,
        input: Arc<ExactCaptureInput>,
        scope: ContentInventoryScope,
        pass: ExactFilePass,
    ) -> Result<ExactCaptureObservation, CapabilityError> {
        let observed = self.inner.capture(input, scope, pass).await?;
        if self.replace
            && pass == ExactFilePass::VerifyContent
            && !self.replaced.swap(true, Ordering::SeqCst)
        {
            fs::remove_file(&self.path).map_err(CapabilityError::new)?;
            fs::write(&self.path, &self.replacement).map_err(CapabilityError::new)?;
        }
        Ok(observed)
    }

    async fn journal(
        &self,
        journal: AudioRemovalJournal,
        input: Arc<ExactCaptureInput>,
        pass: ExactFilePass,
    ) -> Result<Vec<ExactRecoveryObservation>, CapabilityError> {
        self.inner.journal(journal, input, pass).await
    }

    async fn processing(
        &self,
        input: ExactProcessingInput,
        pass: ExactFilePass,
    ) -> Result<ExactProcessingObservation, CapabilityError> {
        self.inner.processing(input, pass).await
    }

    async fn scratch(
        &self,
        input: ExactScratchInput,
        pass: ExactFilePass,
    ) -> Result<ExactScratchObservation, CapabilityError> {
        self.inner.scratch(input, pass).await
    }

    async fn verify_scope_held(&self) -> Result<bool, CapabilityError> {
        self.inner.verify_scope_held().await
    }

    async fn reference_names(
        &self,
        kind: ExactReferenceKind,
        references: &[ExactSavedReference],
    ) -> Result<Vec<Option<ExactReferenceName>>, CapabilityError> {
        self.inner.reference_names(kind, references).await
    }
}

async fn review_input(library: &Library, recording: &str) -> ReviewRecordingDeletionInput {
    ReviewRecordingDeletionInput {
        recording_id: recording.into(),
        library: LocalStorageInspection {
            root: library.root.clone(),
            database: library.database.clone(),
        }
        .owned_audio_scope()
        .await
        .unwrap(),
        at_ms: NOW,
    }
}

struct DiscardBoundaryProbe {
    inner: LocalExactOwnedFileInspection,
    acquire_count: AtomicUsize,
    pause_acquire_on: AtomicUsize,
    acquired_save: Arc<tokio::sync::Semaphore>,
    release_save: Arc<tokio::sync::Semaphore>,
    exclusive_count: AtomicUsize,
    pause_exclusive_on: AtomicUsize,
    acquired_exclusive: Arc<tokio::sync::Semaphore>,
    release_exclusive: Arc<tokio::sync::Semaphore>,
}

#[async_trait::async_trait]
impl RecordingWorkOwnership for DiscardBoundaryProbe {
    async fn try_acquire(
        &self,
        recording_id: &str,
        access: RecordingWorkAccess,
    ) -> Result<Option<Box<dyn RecordingWorkLease>>, RecordingWorkError> {
        let lease = RecordingWorkOwnership::try_acquire(&self.inner, recording_id, access).await?;
        if matches!(access, RecordingWorkAccess::Exclusive) && lease.is_some() {
            let count = self.exclusive_count.fetch_add(1, Ordering::SeqCst) + 1;
            if count == self.pause_exclusive_on.load(Ordering::SeqCst) {
                self.acquired_exclusive.add_permits(1);
                tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    self.release_exclusive.acquire(),
                )
                .await
                .expect("test did not release exclusive gate")
                .unwrap()
                .forget();
            }
        }
        Ok(lease)
    }
}

#[async_trait::async_trait]
impl ContentRemovalReviewOwnership for DiscardBoundaryProbe {
    async fn current_library(
        &self,
        library: &jesinia_application::storage::content::removal::OwnedAudioScope,
    ) -> Result<bool, ExactFileGuardError> {
        self.inner.current_library(library).await
    }

    async fn provision_storage_marker(
        &self,
        library: &jesinia_application::storage::content::removal::OwnedAudioScope,
    ) -> Result<(), ExactFileGuardError> {
        self.inner.provision_storage_marker(library).await
    }
}

#[async_trait::async_trait]
impl ExactOwnedFileInspection for DiscardBoundaryProbe {
    async fn acquire(
        &self,
        expected: &jesinia_application::storage::content::removal::OwnedAudioScope,
    ) -> Result<Box<dyn ExactOwnedFileAccess>, ExactFileGuardError> {
        let count = self.acquire_count.fetch_add(1, Ordering::SeqCst) + 1;
        let access = ExactOwnedFileInspection::acquire(&self.inner, expected).await?;
        if count == self.pause_acquire_on.load(Ordering::SeqCst) {
            self.acquired_save.add_permits(1);
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                self.release_save.acquire(),
            )
            .await
            .expect("test did not release save gate")
            .unwrap()
            .forget();
        }
        Ok(access)
    }
}

fn legacy_running_run(seed: &Seed, id: &str) -> ProcessingRun {
    let request = RunProcessingInput {
        recording_id: seed.id.clone(),
        track_id: seed.track.clone(),
        model: "fixture".into(),
        start_ms: 0,
        duration_ms: None,
        word_timestamps: false,
    };
    ProcessingRun {
        id: id.into(),
        recording_id: seed.id.clone(),
        kind: "transcription".into(),
        model: "fixture".into(),
        model_revision: "1".into(),
        started_at: THEN.into(),
        completed_at: None,
        status: "running".into(),
        result: json!({}),
        error: None,
        configuration: json!({
            "request": request,
            "track": {"id": seed.track, "recording_id": seed.id},
            "ownership_protocol": OWNERSHIP_PROTOCOL,
            "control_protocol": CONTROL_PROTOCOL,
        }),
    }
}

async fn pending_preview(library: &Library, seed: &Seed) -> TranscriptCandidate {
    let revision = library
        .store
        .transcript_selection(&seed.id)
        .await
        .unwrap()
        .unwrap()
        .revision;
    library
        .store
        .create_transcript_candidate(&CreateTranscriptCandidate {
            recording_id: seed.id.clone(),
            expected_revision: revision,
            track_ids: vec![seed.track.clone()],
            model: "fixture".into(),
            model_revision: "1".into(),
        })
        .await
        .unwrap()
}

async fn hold_run_lease(library: &Library, run_id: &str) -> Box<dyn ProcessingLease> {
    FileProcessingOwnership::for_database(&library.database)
        .unwrap()
        .try_acquire(run_id)
        .await
        .unwrap()
        .unwrap()
}

fn ready(outcome: RecordingDeletionReviewOutcome) -> RecordingDeletionReview {
    match outcome {
        RecordingDeletionReviewOutcome::Ready(review) => *review,
        RecordingDeletionReviewOutcome::Blocked { report } => {
            panic!("review blocked: {:?}", report.blockers)
        }
    }
}

#[tokio::test]
async fn simultaneous_running_work_and_preview_stop_and_wait_before_one_deletion() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let run = legacy_running_run(&seed, &uuid::Uuid::new_v4().to_string());
    library.store.start(&run).await.unwrap();
    let preview = pending_preview(&library, &seed).await;
    let held = hold_run_lease(&library, &run.id).await;
    let service = deletion_service(&library).await;

    let review = ready(
        service
            .review(review_input(&library, &seed.id).await)
            .await
            .unwrap(),
    );
    assert_eq!(review.pending_speaker_choices, 0);
    assert_eq!(review.stops_running_runs, 1);
    assert!(review.discards_preview);

    let first = service.confirm(&review, NOW + 1).await.unwrap();
    let RecordingDeletionOutcome::Stopping(pending) = first else {
        panic!("active lease was not waited for");
    };
    assert_eq!(pending.stopping_runs, 1);
    assert!(!pending.waiting_for_recording_work);
    let stored = library.store.run(&run.id).await.unwrap().unwrap();
    assert_eq!(stored.status, "running");
    assert!(
        stored.configuration["cancellation_requested_at"]
            .as_str()
            .is_some()
    );
    assert!(library.store.detail(&seed.id).await.unwrap().is_some());
    assert!(seed.path.is_file());
    assert_eq!(
        library
            .store
            .transcript_candidate(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .id,
        preview.id
    );
    assert!(
        FileProcessingOwnership::for_database(&library.database)
            .unwrap()
            .try_acquire(&run.id)
            .await
            .unwrap()
            .is_none()
    );

    // The owner settles its run, but its lease is still held: deletion must
    // wait rather than weakening the lease or touching the preview.
    let mut stopped = stored;
    stopped.status = "interrupted".into();
    stopped.completed_at = Some(THEN.into());
    stopped.error = Some("synthetic cancellation".into());
    library.store.finish(&stopped, &[]).await.unwrap();
    let still_held = service.confirm(&review, NOW + 2).await.unwrap();
    assert!(matches!(
        still_held,
        RecordingDeletionOutcome::Stopping(RecordingDeletionPending {
            stopping_runs: 1,
            ..
        })
    ));
    assert!(library.store.detail(&seed.id).await.unwrap().is_some());
    assert!(
        library
            .store
            .transcript_candidate(&seed.id)
            .await
            .unwrap()
            .is_some()
    );
    drop(held);

    let RecordingDeletionOutcome::Deleted(receipt) =
        service.confirm(&review, NOW + 3).await.unwrap()
    else {
        panic!("confirmed deletion did not finish");
    };
    assert_eq!(receipt.recording_id, seed.id);
    assert!(receipt.completed_at_ms.is_some());
    assert!(library.store.detail(&seed.id).await.unwrap().is_none());
    assert!(!seed.path.exists());
    assert!(
        library
            .store
            .transcript_candidate(&seed.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn shared_recording_work_waits_before_prepare_and_commit_without_losing_preview() {
    let library = Library::new().await;
    let direct = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &direct, A);
    gate(&library).await;
    let direct_preview = pending_preview(&library, &direct).await;
    let direct_service = deletion_service(&library).await;
    let direct_review = ready(
        direct_service
            .review(review_input(&library, &direct.id).await)
            .await
            .unwrap(),
    );
    let work = LocalRecordingWorkOwnership::new(&library.database);
    let held = work
        .try_acquire(&direct.id, RecordingWorkAccess::Shared)
        .await
        .unwrap()
        .unwrap();
    match direct_service
        .confirm(&direct_review, NOW + 1)
        .await
        .unwrap()
    {
        RecordingDeletionOutcome::Stopping(pending) => {
            assert_eq!(pending.stopping_runs, 0);
            assert!(pending.waiting_for_recording_work);
        }
        _ => panic!("shared recording work did not wait"),
    }
    assert!(library.store.detail(&direct.id).await.unwrap().is_some());
    assert!(direct.path.is_file());
    assert_eq!(
        library
            .store
            .transcript_candidate(&direct.id)
            .await
            .unwrap()
            .unwrap()
            .id,
        direct_preview.id
    );
    drop(held);
    let RecordingDeletionOutcome::Deleted(_) = direct_service
        .confirm(&direct_review, NOW + 2)
        .await
        .unwrap()
    else {
        panic!("direct confirmation did not finish after shared work ended");
    };
    assert!(!direct.path.exists());

    let split_library = Library::new().await;
    let split = split_library.seed(B, None, &TEXT).await;
    captured_sidecars(&split_library, &split, B);
    gate(&split_library).await;
    let split_preview = pending_preview(&split_library, &split).await;
    let split_service = deletion_service(&split_library).await;
    let split_review = ready(
        split_service
            .review(review_input(&split_library, &split.id).await)
            .await
            .unwrap(),
    );
    let split_work = LocalRecordingWorkOwnership::new(&split_library.database);
    let held = split_work
        .try_acquire(&split.id, RecordingWorkAccess::Shared)
        .await
        .unwrap()
        .unwrap();
    match split_service.prepare(&split_review, NOW + 3).await.unwrap() {
        RecordingDeletionPrepareOutcome::Waiting(pending) => {
            assert_eq!(pending.stopping_runs, 0);
            assert!(pending.waiting_for_recording_work);
        }
        _ => panic!("shared recording work did not wait in prepare"),
    }
    assert!(
        split_library
            .store
            .detail(&split.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(split.path.is_file());
    assert_eq!(
        split_library
            .store
            .transcript_candidate(&split.id)
            .await
            .unwrap()
            .unwrap()
            .id,
        split_preview.id
    );
    drop(held);
    assert!(matches!(
        split_service.prepare(&split_review, NOW + 4).await.unwrap(),
        RecordingDeletionPrepareOutcome::Ready
    ));

    let late_held = split_work
        .try_acquire(&split.id, RecordingWorkAccess::Shared)
        .await
        .unwrap()
        .unwrap();
    match split_service
        .execute_confirmed(&split_review, NOW + 5)
        .await
        .unwrap()
    {
        RecordingDeletionOutcome::Stopping(pending) => {
            assert_eq!(pending.stopping_runs, 0);
            assert!(pending.waiting_for_recording_work);
        }
        _ => panic!("late shared recording work was not stopped before discard"),
    }
    assert!(
        split_library
            .store
            .detail(&split.id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(split.path.is_file());
    assert_eq!(
        split_library
            .store
            .transcript_candidate(&split.id)
            .await
            .unwrap()
            .unwrap()
            .id,
        split_preview.id
    );
    for table in [
        "content_removal_reviews",
        "content_removal_intents",
        "transcript_deletions",
    ] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&split_library.pool)
                .await
                .unwrap(),
            0
        );
    }
    drop(late_held);
    let RecordingDeletionOutcome::Deleted(_) = split_service
        .execute_confirmed(&split_review, NOW + 6)
        .await
        .unwrap()
    else {
        panic!("late shared work race did not finish on the same token");
    };
    assert!(!split.path.exists());
}

#[tokio::test]
async fn shared_recording_work_is_blocked_through_preview_discard_and_save() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let preview = pending_preview(&library, &seed).await;
    let probe = Arc::new(DiscardBoundaryProbe {
        inner: LocalExactOwnedFileInspection {
            root: library.root.clone(),
            database: library.database.clone(),
        },
        acquire_count: AtomicUsize::new(0),
        pause_acquire_on: AtomicUsize::new(usize::MAX),
        acquired_save: Arc::new(tokio::sync::Semaphore::new(0)),
        release_save: Arc::new(tokio::sync::Semaphore::new(0)),
        exclusive_count: AtomicUsize::new(0),
        pause_exclusive_on: AtomicUsize::new(usize::MAX),
        acquired_exclusive: Arc::new(tokio::sync::Semaphore::new(0)),
        release_exclusive: Arc::new(tokio::sync::Semaphore::new(0)),
    });
    let service = deletion_service_with_inspection(&library, probe.clone()).await;
    let review = ready(
        service
            .review(review_input(&library, &seed.id).await)
            .await
            .unwrap(),
    );
    let work = LocalRecordingWorkOwnership::new(&library.database);
    assert!(matches!(
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            service.prepare(&review, NOW + 1)
        )
        .await
        .expect("prepare timed out")
        .unwrap(),
        RecordingDeletionPrepareOutcome::Ready
    ));
    // Arm the phase gates only after prepare completed. The first exclusive
    // acquire below is therefore execution's discard/save guard.
    let next_exclusive = probe.exclusive_count.load(Ordering::SeqCst) + 1;
    let next_file_inspection = probe.acquire_count.load(Ordering::SeqCst) + 1;
    probe
        .pause_exclusive_on
        .store(next_exclusive, Ordering::SeqCst);
    probe
        .pause_acquire_on
        .store(next_file_inspection, Ordering::SeqCst);
    let execute = tokio::spawn(async move { service.execute_confirmed(&review, NOW + 1).await });

    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        probe.acquired_exclusive.acquire(),
    )
    .await
    .expect("execution exclusive lease timed out")
    .unwrap()
    .forget();
    assert!(
        work.try_acquire(&seed.id, RecordingWorkAccess::Shared)
            .await
            .unwrap()
            .is_none(),
        "shared work entered while the exclusive lease guarded discard"
    );
    assert_eq!(
        library
            .store
            .transcript_candidate(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .id,
        preview.id
    );
    assert!(seed.path.is_file());
    assert_eq!(probe.exclusive_count.load(Ordering::SeqCst), next_exclusive);
    probe.release_exclusive.add_permits(1);

    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        probe.acquired_save.acquire(),
    )
    .await
    .expect("preview discard/save file inspection timed out")
    .unwrap()
    .forget();
    assert_eq!(
        probe.acquire_count.load(Ordering::SeqCst),
        next_file_inspection
    );
    assert!(
        library
            .store
            .transcript_candidate(&seed.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        work.try_acquire(&seed.id, RecordingWorkAccess::Shared)
            .await
            .unwrap()
            .is_none(),
        "shared work entered after preview discard during saved review"
    );
    assert!(seed.path.is_file());
    probe.release_save.add_permits(1);

    let RecordingDeletionOutcome::Deleted(_) =
        tokio::time::timeout(std::time::Duration::from_secs(5), execute)
            .await
            .expect("confirmed deletion task timed out")
            .unwrap()
            .unwrap()
    else {
        panic!("guarded deletion did not finish after shared-work probes");
    };
    assert!(!seed.path.exists());
    let remaining = work
        .try_acquire(&seed.id, RecordingWorkAccess::Shared)
        .await
        .unwrap();
    assert!(remaining.is_some());
}

#[tokio::test]
async fn late_candidate_completion_cannot_restore_a_deleted_recording() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let candidate = pending_preview(&library, &seed).await;
    let owner = CandidateRunOwner {
        candidate_id: candidate.id.clone(),
        track_id: seed.track.clone(),
    };
    let request = RunProcessingInput {
        recording_id: seed.id.clone(),
        track_id: seed.track.clone(),
        model: "fixture".into(),
        start_ms: 0,
        duration_ms: None,
        word_timestamps: false,
    };
    let mut attempt = library
        .store
        .start_candidate_run(
            &owner,
            &ProcessingRun {
                id: uuid::Uuid::new_v4().to_string(),
                recording_id: seed.id.clone(),
                kind: "transcription".into(),
                model: "fixture".into(),
                model_revision: "1".into(),
                started_at: THEN.into(),
                completed_at: None,
                status: "running".into(),
                result: json!({}),
                error: None,
                configuration: json!({
                    "request": request,
                    "track": {"id": seed.track, "recording_id": seed.id},
                    "ownership_protocol": OWNERSHIP_PROTOCOL,
                    "control_protocol": CONTROL_PROTOCOL,
                }),
            },
            None,
        )
        .await
        .unwrap();
    let service = deletion_service(&library).await;
    let review = ready(
        service
            .review(review_input(&library, &seed.id).await)
            .await
            .unwrap(),
    );
    assert_eq!(review.stops_running_runs, 1);
    assert!(review.discards_preview);
    let RecordingDeletionOutcome::Deleted(receipt) =
        service.confirm(&review, NOW + 1).await.unwrap()
    else {
        panic!("abandoned run and preview were not deleted together");
    };
    assert!(receipt.completed_at_ms.is_some());
    assert!(library.store.detail(&seed.id).await.unwrap().is_none());

    attempt.status = "completed".into();
    attempt.completed_at = Some(THEN.into());
    attempt.result = json!({"late": true});
    let late = TranscriptSegment {
        id: format!("{}-late", attempt.id),
        recording_id: seed.id.clone(),
        run_id: attempt.id.clone(),
        track_id: Some(seed.track.clone()),
        ordinal: 0,
        start_ms: Some(0),
        end_ms: Some(999),
        text: "late synthetic words".into(),
        speaker_claim: None,
        evidence: json!({}),
    };
    assert!(matches!(
        library
            .store
            .finish_candidate_run(&owner, &attempt, &[late])
            .await,
        Err(TranscriptCandidateError::NotFound)
    ));
    assert!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM segments WHERE recording_id=?1")
            .bind(&seed.id)
            .fetch_one(&library.pool)
            .await
            .unwrap()
            == 0
    );
    assert!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM transcript_candidates WHERE recording_id=?1"
        )
        .bind(&seed.id)
        .fetch_one(&library.pool)
        .await
        .unwrap()
            == 0
    );
}

#[tokio::test]
async fn stale_confirmation_keeps_recording_preview_and_audio() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let preview = pending_preview(&library, &seed).await;
    let service = deletion_service(&library).await;
    let review = ready(
        service
            .review(review_input(&library, &seed.id).await)
            .await
            .unwrap(),
    );
    assert!(review.discards_preview);
    library
        .store
        .rename(&seed.id, "changed after deletion review")
        .await
        .unwrap();
    assert!(matches!(
        service.confirm(&review, NOW + 1).await,
        Err(RecordingDeletionError::StaleConfirmation)
    ));
    assert!(library.store.detail(&seed.id).await.unwrap().is_some());
    assert!(seed.path.is_file());
    assert_eq!(
        library
            .store
            .transcript_candidate(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .id,
        preview.id
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM transcript_deletions")
            .fetch_one(&library.pool)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn same_path_replacement_between_review_and_confirm_keeps_replacement_and_preview() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let preview = pending_preview(&library, &seed).await;
    let service = deletion_service(&library).await;
    let review = ready(
        service
            .review(review_input(&library, &seed.id).await)
            .await
            .unwrap(),
    );
    let replacement = b"synthetic replacement audio at the same path";
    fs::remove_file(&seed.path).unwrap();
    fs::write(&seed.path, replacement).unwrap();
    assert!(matches!(
        service.confirm(&review, NOW + 1).await,
        Err(RecordingDeletionError::StaleConfirmation)
    ));
    assert_eq!(fs::read(&seed.path).unwrap(), replacement);
    assert!(library.store.detail(&seed.id).await.unwrap().is_some());
    assert_eq!(
        library
            .store
            .transcript_candidate(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .id,
        preview.id
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM transcript_deletions")
            .fetch_one(&library.pool)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn stale_change_at_final_handoff_is_not_authorized() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    pending_preview(&library, &seed).await;
    let service = deletion_service(&library).await;
    let review = ready(
        service
            .review(review_input(&library, &seed.id).await)
            .await
            .unwrap(),
    );
    sqlx::query(
        "CREATE TRIGGER fixture_change_at_handoff
         AFTER DELETE ON transcript_candidates
         BEGIN
             UPDATE recordings SET title_override='changed at final handoff'
             WHERE id=OLD.recording_id;
         END",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    assert!(matches!(
        service.confirm(&review, NOW + 1).await,
        Err(RecordingDeletionError::StaleConfirmation)
    ));
    let detail = library.store.detail(&seed.id).await.unwrap().unwrap();
    assert_eq!(
        detail.recording.title_override.as_deref(),
        Some("changed at final handoff")
    );
    assert!(seed.path.is_file());
    for table in [
        "content_removal_reviews",
        "content_removal_intents",
        "transcript_deletions",
    ] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&library.pool)
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn same_path_replacement_at_final_handoff_is_not_authorized() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    pending_preview(&library, &seed).await;
    let replacement = b"synthetic final-handoff replacement audio".to_vec();
    let inspection = Arc::new(HandoffReplacement {
        inner: LocalExactOwnedFileInspection {
            root: library.root.clone(),
            database: library.database.clone(),
        },
        path: seed.path.clone(),
        replacement: replacement.clone(),
        replace_on_acquire: AtomicUsize::new(0),
        acquires: AtomicUsize::new(0),
    });
    let service = deletion_service_with_inspection(&library, inspection.clone()).await;
    let review = ready(
        service
            .review(review_input(&library, &seed.id).await)
            .await
            .unwrap(),
    );
    inspection.replace_on_acquire.store(
        inspection.acquires.load(Ordering::SeqCst) + 2,
        Ordering::SeqCst,
    );
    assert!(matches!(
        service.confirm(&review, NOW + 1).await,
        Err(RecordingDeletionError::StaleConfirmation)
    ));
    assert_eq!(fs::read(&seed.path).unwrap(), replacement);
    assert!(library.store.detail(&seed.id).await.unwrap().is_some());
    for table in [
        "content_removal_reviews",
        "content_removal_intents",
        "transcript_deletions",
    ] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&library.pool)
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn new_processing_and_preview_at_handoff_are_not_silently_included() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    pending_preview(&library, &seed).await;
    let service = deletion_service(&library).await;
    let review = ready(
        service
            .review(review_input(&library, &seed.id).await)
            .await
            .unwrap(),
    );
    let new_run = uuid::Uuid::new_v4().to_string();
    let trigger = format!(
        "CREATE TRIGGER fixture_new_work_at_handoff
         AFTER DELETE ON transcript_candidates
         BEGIN
             INSERT INTO transcript_candidates
                 (recording_id, id, base_revision, model, model_revision, whole_recording)
             VALUES
                 (OLD.recording_id, 'new-handoff-preview', OLD.base_revision,
                  'fixture', '2', OLD.whole_recording);
             INSERT INTO transcript_candidate_sources
                 (recording_id, candidate_id, track_id, usable_full_source)
             VALUES
                 (OLD.recording_id, 'new-handoff-preview', '{}', 0);
             INSERT INTO runs(id, recording_id, kind, status, data)
             VALUES
                 ('{}', OLD.recording_id, 'transcription', 'running',
                  json_object(
                      'id', '{}',
                      'recording_id', OLD.recording_id,
                      'kind', 'transcription',
                      'model', 'fixture',
                      'model_revision', '1',
                      'started_at', '2026-01-01T00:00:00Z',
                      'completed_at', NULL,
                      'status', 'running',
                      'result', json('{{}}'),
                      'error', NULL,
                      'configuration', json('{{}}')));
         END",
        seed.track, new_run, new_run
    );
    sqlx::query(&trigger).execute(&library.pool).await.unwrap();
    assert!(matches!(
        service.confirm(&review, NOW + 1).await,
        Ok(RecordingDeletionOutcome::Blocked { .. })
    ));
    assert!(library.store.detail(&seed.id).await.unwrap().is_some());
    assert!(seed.path.is_file());
    assert_eq!(
        library
            .store
            .transcript_candidate(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .id,
        "new-handoff-preview"
    );
    assert_eq!(
        library.store.run(&new_run).await.unwrap().unwrap().status,
        "running"
    );
    for table in [
        "content_removal_reviews",
        "content_removal_intents",
        "transcript_deletions",
    ] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&library.pool)
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn protected_and_linked_recording_remains_blocked() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let preview = pending_preview(&library, &seed).await;
    library.profile().await;
    library.enroll(&seed).await;
    library
        .store
        .set_content_protection(&SetContentProtectionInput {
            recording_id: seed.id.clone(),
            keep_indefinitely: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    let service = deletion_service(&library).await;
    let RecordingDeletionReviewOutcome::Blocked { report } = service
        .review(review_input(&library, &seed.id).await)
        .await
        .unwrap()
    else {
        panic!("protected recording was offered for deletion");
    };
    assert!(
        report
            .blockers
            .contains(&ContentRemovalReviewBlocker::Dependency(
                InventoryDependency::RecordingProtection
            ))
    );
    assert!(
        report
            .blockers
            .contains(&ContentRemovalReviewBlocker::Dependency(
                InventoryDependency::LinkedEnrollment
            ))
    );
    assert!(library.store.detail(&seed.id).await.unwrap().is_some());
    assert!(seed.path.is_file());
    assert_eq!(
        library
            .store
            .transcript_candidate(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .id,
        preview.id
    );
    assert!(
        library
            .store
            .content_protection(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .keep_indefinitely
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM transcript_deletions")
            .fetch_one(&library.pool)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn normal_single_recording_deletion_preserves_unrelated_data_and_profiles() {
    use jesinia_application::{
        capture::{CaptureExclusion, CaptureRecoveryQueries},
        speakers::SpeakerQueries,
    };

    let library = Library::new().await;
    let deleted = library
        .seed(A, None, &["delete only this synthetic marker"])
        .await;
    let kept = library
        .seed(B, None, &["keep unrelated synthetic marker"])
        .await;
    captured_sidecars(&library, &deleted, A);
    captured_sidecars(&library, &kept, B);
    gate(&library).await;
    library.profile().await;
    let independent = SpeakerProfile {
        id: uuid::Uuid::new_v4().to_string(),
        name: "Independent synthetic person".into(),
        created_at: THEN.into(),
    };
    library.store.create_profile(&independent).await.unwrap();
    let service = deletion_service(&library).await;
    let review = ready(
        service
            .review(review_input(&library, &deleted.id).await)
            .await
            .unwrap(),
    );
    assert_eq!(review.stops_running_runs, 0);
    assert!(!review.discards_preview);
    assert!(review.report.blockers.is_empty());
    assert!(review.report.manifest.is_some());

    let RecordingDeletionOutcome::Deleted(receipt) =
        service.confirm(&review, NOW + 1).await.unwrap()
    else {
        panic!("normal recording deletion was blocked");
    };
    assert_eq!(receipt.recording_id, deleted.id);
    assert_eq!(receipt.scope, ContentInventoryScope::WholeRecording);
    assert!(receipt.completed_at_ms.is_some());
    assert!(library.store.detail(&deleted.id).await.unwrap().is_none());
    assert!(!deleted.path.exists());
    assert!(library.store.detail(&kept.id).await.unwrap().is_some());
    assert!(kept.path.is_file());
    assert!(kept.path.with_file_name("transcript.json").is_file());
    assert_eq!(
        library
            .store
            .list(Some("keep unrelated synthetic marker"))
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        library
            .store
            .profiles()
            .await
            .unwrap()
            .iter()
            .any(|profile| profile.id == independent.id)
    );
    let session = CaptureSessionId::parse(A).unwrap();
    assert_eq!(
        library
            .store
            .exclusions(std::slice::from_ref(&session))
            .await
            .unwrap()
            .get(&session),
        Some(&CaptureExclusion::Removed)
    );
    let copy = service.confirm(&review, NOW + 2).await.unwrap();
    let RecordingDeletionOutcome::Deleted(copy) = copy else {
        panic!("exact confirmation retry lost its receipt");
    };
    assert_eq!(copy.completed_at_ms, receipt.completed_at_ms);
}

const QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
const QUEUE_VOICE_MODEL: &str = "speakrs-community-1-cpu";

struct QueueModels;

#[async_trait::async_trait]
impl jesinia_application::LocalModels for QueueModels {
    async fn selection(&self) -> Result<jesinia_application::ModelSelection, CapabilityError> {
        Ok(jesinia_application::ModelSelection {
            embedding: QUEUE_VOICE_MODEL.into(),
            ..Default::default()
        })
    }
    async fn list(&self) -> Result<Vec<jesinia_application::ModelInfo>, CapabilityError> {
        Ok(vec![])
    }
    async fn select(&self, _: &str) -> Result<(), CapabilityError> {
        Ok(())
    }
    async fn select_embedding(&self, _: &str) -> Result<(), CapabilityError> {
        Ok(())
    }
    async fn install(&self, id: &str) -> Result<jesinia_application::ModelInfo, CapabilityError> {
        self.readiness(id).await
    }
    async fn verify(&self, id: &str) -> Result<jesinia_application::ModelInfo, CapabilityError> {
        self.readiness(id).await
    }
    async fn readiness(&self, id: &str) -> Result<jesinia_application::ModelInfo, CapabilityError> {
        Ok(jesinia_application::ModelInfo {
            experimental_word_timestamps: false,
            id: id.into(),
            category: "embedding".into(),
            revision: "1".into(),
            installed: true,
            verified: true,
            bytes: None,
            license: "synthetic".into(),
            path: None,
            detail: json!({"provides_voice_embeddings": true}),
        })
    }
    async fn remove(&self, _: &str) -> Result<(), CapabilityError> {
        Ok(())
    }
}

#[derive(Default)]
struct HeldEmbeddings {
    hold: AtomicBool,
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl jesinia_application::processing::VoiceEmbeddings for HeldEmbeddings {
    async fn embed(
        &self,
        request: &jesinia_application::processing::EmbeddingRequest,
    ) -> Result<jesinia_application::processing::EmbeddingOutput, CapabilityError> {
        assert!(request.yields_to_dictation);
        if self.hold.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        let (space, revision) =
            jesinia_domain::recognition::embedding_identity(&request.model, "1")
                .ok_or_else(|| CapabilityError::message("unsupported synthetic embedding model"))?;
        Ok(jesinia_application::processing::EmbeddingOutput {
            model: space.into(),
            revision,
            vector: vec![1.0, 0.0],
            metrics: json!({"mock": true}),
        })
    }
}

async fn long_native_seed(library: &Library, session: &str, texts: &[&str]) -> Seed {
    let session = CaptureSessionId::parse(session).unwrap();
    let id = session.recording_id();
    let track = format!("track-{id}");
    let path = library
        .root
        .join(format!("captures/{}/microphone-raw.caf", session.as_str()));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"synthetic owned audio for queued speaker decisions").unwrap();
    let mut audio = fixture_audio_track(&id, &track, TrackKind::Microphone, &path).await;
    audio.duration_ms = Some(10_000);
    library
        .store
        .import(&ImportBundle {
            recording: Recording {
                id: id.clone(),
                source_key: session.source_key(),
                source_kind: "meeting".into(),
                source_title: "Fixture".into(),
                title_override: None,
                generated_title: None,
                created_at: THEN.into(),
                duration_ms: Some(10_000),
                metadata: json!({"capture_mode":"meeting"}),
            },
            tracks: vec![audio],
            segments: vec![],
            original: json!({"transcript":null}),
            warnings: vec![],
        })
        .await
        .unwrap();
    let candidate = library
        .store
        .create_transcript_candidate(&CreateTranscriptCandidate {
            recording_id: id.clone(),
            expected_revision: 0,
            track_ids: vec![track.clone()],
            model: "fixture".into(),
            model_revision: "1".into(),
        })
        .await
        .unwrap();
    let owner = CandidateRunOwner {
        candidate_id: candidate.id.clone(),
        track_id: track.clone(),
    };
    let request = RunProcessingInput {
        recording_id: id.clone(),
        track_id: track.clone(),
        model: "fixture".into(),
        start_ms: 0,
        duration_ms: None,
        word_timestamps: false,
    };
    let run_id = uuid::Uuid::new_v4().to_string();
    let mut run = library
        .store
        .start_candidate_run(
            &owner,
            &ProcessingRun {
                id: run_id.clone(),
                recording_id: id.clone(),
                kind: "transcription".into(),
                model: "fixture".into(),
                model_revision: "1".into(),
                started_at: THEN.into(),
                completed_at: None,
                status: "running".into(),
                result: json!({}),
                error: None,
                configuration: json!({
                    "request": request,
                    "track": {"id": track, "recording_id": id},
                    "ownership_protocol": OWNERSHIP_PROTOCOL,
                    "control_protocol": CONTROL_PROTOCOL,
                }),
            },
            None,
        )
        .await
        .unwrap();
    run.status = "completed".into();
    run.completed_at = Some(THEN.into());
    let segments = texts
        .iter()
        .enumerate()
        .map(|(ordinal, text)| {
            let start = ordinal as i64 * 5_000;
            let end = start + 4_000;
            TranscriptSegment {
                id: format!("{run_id}-{ordinal}"),
                recording_id: id.clone(),
                run_id: run_id.clone(),
                track_id: Some(track.clone()),
                ordinal,
                start_ms: Some(start),
                end_ms: Some(end),
                text: (*text).into(),
                speaker_claim: None,
                evidence: json!({"local_start_ms": start, "local_end_ms": end}),
            }
        })
        .collect::<Vec<_>>();
    library
        .store
        .finish_candidate_run(&owner, &run, &segments)
        .await
        .unwrap();
    Seed {
        id,
        track,
        run: run_id,
        path,
    }
}

#[tokio::test]
async fn held_speaker_decision_waits_for_recording_deletion_and_pending_queue_retires() {
    use jesinia_application::speakers::{
        EnqueueSpeakerDecision, EnqueueSpeakerDecisionOutcome, ExecuteSpeakerDecisionInput,
        SpeakerDecisionExecution, SpeakerDecisionExecutor, SpeakerDecisionQueueQueries,
        SpeakerDecisionQueueStatus, SpeakerDecisionQueueWrites, SpeakerQueries,
    };

    let library = Library::new().await;
    let deleted = long_native_seed(
        &library,
        A,
        &[
            "delete this first synthetic marker",
            "delete this second synthetic marker",
        ],
    )
    .await;
    let kept = long_native_seed(&library, B, &["keep unrelated synthetic marker"]).await;
    captured_sidecars(&library, &deleted, A);
    captured_sidecars(&library, &kept, B);
    gate(&library).await;
    library.profile().await;
    library.enroll(&kept).await;
    library
        .store
        .create_profile(&SpeakerProfile {
            id: "person".into(),
            name: "Queued synthetic person".into(),
            created_at: THEN.into(),
        })
        .await
        .unwrap();

    let detail = library.store.detail(&deleted.id).await.unwrap().unwrap();
    for (id, segment, profile) in [
        ("held-decision", detail.segments[0].id.clone(), "person"),
        ("pending-decision", detail.segments[1].id.clone(), "person"),
    ] {
        let item = EnqueueSpeakerDecision::from_individual(
            id.into(),
            deleted.id.clone(),
            segment,
            profile.into(),
            &detail,
            THEN.into(),
        )
        .unwrap();
        assert!(matches!(
            library.store.enqueue_speaker_decision(&item).await.unwrap(),
            EnqueueSpeakerDecisionOutcome::Enqueued(_)
        ));
    }
    let embeddings = Arc::new(HeldEmbeddings {
        hold: AtomicBool::new(true),
        ..Default::default()
    });
    let models = Arc::new(QueueModels);
    let executor = Arc::new(SpeakerDecisionExecutor::new(
        library.store.clone(),
        library.store.clone(),
        library.store.clone(),
        embeddings.clone(),
        models,
        Arc::new(LocalAudioIdentity),
        Arc::new(LocalRecordingWorkOwnership::new(&library.database)),
    ));
    let claimed = library
        .store
        .claim_next_speaker_decision(
            "queue-worker",
            "2026-01-01T00:00:01Z",
            "2026-01-01T00:02:00Z",
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, "held-decision");
    let token = claimed.claim.as_ref().unwrap().token.clone();
    assert_eq!(
        library
            .store
            .speaker_decision_entry("pending-decision")
            .await
            .unwrap()
            .unwrap()
            .status,
        SpeakerDecisionQueueStatus::Queued
    );
    let executing = {
        let executor = executor.clone();
        tokio::spawn(async move {
            executor
                .execute_claimed(ExecuteSpeakerDecisionInput {
                    decision_id: "held-decision".into(),
                    claim_token: token,
                })
                .await
        })
    };
    tokio::time::timeout(QUEUE_WAIT, embeddings.entered.notified())
        .await
        .expect("held embedding did not start");

    let service = deletion_service(&library).await;
    let review = ready(
        service
            .review(review_input(&library, &deleted.id).await)
            .await
            .unwrap(),
    );
    assert_eq!(review.pending_speaker_choices, 2);
    let while_held = tokio::time::timeout(QUEUE_WAIT, service.confirm(&review, NOW + 1))
        .await
        .expect("confirm did not return while embedding was held")
        .unwrap();
    let RecordingDeletionOutcome::Stopping(pending) = while_held else {
        panic!("held recording work did not make deletion wait");
    };
    assert_eq!(pending.stopping_runs, 0);
    assert!(pending.waiting_for_recording_work);
    assert!(library.store.detail(&deleted.id).await.unwrap().is_some());
    assert!(deleted.path.is_file());
    assert_eq!(
        library
            .store
            .speaker_decision_entry("held-decision")
            .await
            .unwrap()
            .unwrap()
            .status,
        SpeakerDecisionQueueStatus::Cancelled
    );
    assert_eq!(
        library
            .store
            .speaker_decision_entry("pending-decision")
            .await
            .unwrap()
            .unwrap()
            .status,
        SpeakerDecisionQueueStatus::Cancelled
    );

    embeddings.resume.notify_one();
    let executed = tokio::time::timeout(QUEUE_WAIT, executing)
        .await
        .expect("queued execution did not finish")
        .unwrap()
        .unwrap();
    assert!(matches!(executed, SpeakerDecisionExecution::Cancelled));
    assert_eq!(
        library
            .store
            .speaker_decision_entry("held-decision")
            .await
            .unwrap()
            .unwrap()
            .status,
        SpeakerDecisionQueueStatus::Cancelled
    );
    assert_eq!(
        library
            .store
            .speaker_decision_entry("pending-decision")
            .await
            .unwrap()
            .unwrap()
            .status,
        SpeakerDecisionQueueStatus::Cancelled
    );
    let detail = library.store.detail(&deleted.id).await.unwrap().unwrap();
    assert!(detail.corrections.is_empty());
    assert!(
        library
            .store
            .examples(Some("person"))
            .await
            .unwrap()
            .is_empty()
    );

    let continued = tokio::time::timeout(QUEUE_WAIT, service.confirm(&review, NOW + 2))
        .await
        .expect("confirm did not finish after release")
        .unwrap();
    let RecordingDeletionOutcome::Deleted(receipt) = continued else {
        panic!("same review did not continue in place after active work finished");
    };
    assert_eq!(receipt.recording_id, deleted.id);

    let reopened = SqliteStore::new(open_existing(&library.database).await.unwrap());
    assert!(reopened.detail(&deleted.id).await.unwrap().is_none());
    assert!(!deleted.path.exists());
    assert!(
        reopened
            .speaker_decision_entry("held-decision")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        reopened
            .speaker_decision_entry("pending-decision")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        reopened
            .speaker_decision_queue(&deleted.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        reopened
            .claim_next_speaker_decision(
                "reopen-worker",
                "2026-01-01T00:03:00Z",
                "2026-01-01T00:04:00Z",
            )
            .await
            .unwrap()
            .is_none()
    );
    assert!(reopened.list(Some("delete this")).await.unwrap().is_empty());
    assert!(reopened.detail(&kept.id).await.unwrap().is_some());
    assert!(kept.path.is_file());
    assert!(kept.path.with_file_name("transcript.json").is_file());
    assert_eq!(
        reopened
            .list(Some("keep unrelated synthetic marker"))
            .await
            .unwrap()
            .len(),
        1
    );
    let profiles = reopened.profiles().await.unwrap();
    assert!(profiles.iter().any(|profile| profile.id == "person"));
    assert!(
        profiles
            .iter()
            .any(|profile| profile.id == "fixture-profile")
    );
    let examples = reopened.examples(None).await.unwrap();
    assert_eq!(examples.len(), 1);
    assert_eq!(examples[0].recording_id, kept.id);
    assert_eq!(examples[0].profile_id, "fixture-profile");
}
