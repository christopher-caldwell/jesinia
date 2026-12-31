use super::{
    capture_source_inventory::captured_sidecars,
    exact_owned_files::{adapter, gate},
    locked_audio_review::review,
    *,
};
use jesinia_application::PersistenceError;
use jesinia_application::storage::content::{
    exact_review::{
        ContentReviewFreshness, ContentReviewStamp, ExactContentReviewQueries,
        ExactContentReviewStore,
    },
    inventory::ContentInventoryScope::{self, TranscriptOnly, WholeRecording},
    removal::{
        AudioRemovalPlanQueries, AudioRemovalPlanState, OwnedAudioLibraryBinding, OwnedAudioScope,
        OwnedAudioScopeInspection,
    },
    removal_review::*,
};
use sha2::{Digest, Sha256};
use sqlx::migrate::Migrator;
use std::{borrow::Cow, future::Future, pin::Pin, sync::Mutex, time::Instant};
use tokio::sync::oneshot;
use uuid::Uuid;

pub(super) async fn selection(
    library: &Library,
    recording: &str,
    scope: ContentInventoryScope,
) -> ContentRemovalReviewSelection {
    let physical = LocalStorageInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    }
    .owned_audio_scope()
    .await
    .unwrap();
    ContentRemovalReviewSelection {
        key: ContentRemovalReviewKey {
            id: Uuid::new_v4(),
            recording_id: recording.into(),
            scope,
        },
        library: physical,
    }
}

pub(super) async fn service<S: ContentRemovalReviewStore + 'static>(
    library: &Library,
    store: Arc<S>,
) -> ContentRemovalReviewService<S> {
    let read = Arc::new(SqliteStore::new(
        open_read_only(&library.database).await.unwrap(),
    ));
    let native = Arc::new(adapter(library));
    ContentRemovalReviewService::new(
        store,
        ContentRemovalReviewPlanner::new(read, native.clone()),
        native,
    )
}

pub(super) fn save(
    selection: &ContentRemovalReviewSelection,
    markers: ReviewMarkerProvision,
) -> SaveContentRemovalReviewInput {
    SaveContentRemovalReviewInput {
        selection: selection.clone(),
        markers,
        at_ms: NOW,
    }
}

pub(super) fn cancel(
    selection: &ContentRemovalReviewSelection,
    expected_revision: i64,
) -> CancelContentRemovalReviewInput {
    CancelContentRemovalReviewInput {
        selection: selection.clone(),
        expected_revision,
        at_ms: NOW + 1,
    }
}

pub(super) fn saved(outcome: SaveContentRemovalReviewOutcome) -> ContentRemovalReviewReceipt {
    match outcome {
        SaveContentRemovalReviewOutcome::Saved(receipt) => receipt,
        SaveContentRemovalReviewOutcome::Blocked(report) => {
            panic!("review blocked: {:?}", report.blockers)
        }
    }
}

async fn counts(library: &Library) -> (i64, i64) {
    sqlx::query_as("SELECT (SELECT count(*) FROM content_removal_reviews), (SELECT count(*) FROM content_removal_review_evidence)")
        .fetch_one(&library.pool).await.unwrap()
}

#[tokio::test]
async fn explicit_marker_provision_both_scopes_and_exact_receipt_replay_after_reopen() {
    use ReviewMarkerProvision::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    library
        .store
        .rename(&seed.id, "private saved title")
        .await
        .unwrap();
    let transcript = selection(&library, &seed.id, TranscriptOnly).await;
    let whole = selection(&library, &seed.id, WholeRecording).await;
    let service1 = service(&library, library.store.clone()).await;
    let marker = library.root.join("fixture.db.storage-access.lock");
    assert!(!marker.exists());
    let blocked = service1
        .save(save(&transcript, ExistingOnly))
        .await
        .unwrap();
    assert!(
        matches!(blocked, SaveContentRemovalReviewOutcome::Blocked(report)
        if report.blockers == [ContentRemovalReviewBlocker::OwnershipUncertain])
    );
    assert!(!marker.exists());
    assert_eq!(counts(&library).await, (0, 0));
    let marker_target = library.root.join("synthetic-marker-target");
    fs::write(&marker_target, b"fixture marker target").unwrap();
    symlink(&marker_target, &marker).unwrap();
    assert!(matches!(
        service1
            .save(save(&transcript, ProvisionStorageMarker))
            .await,
        Err(ContentRemovalReviewPersistenceError::Ownership(_))
    ));
    assert_eq!(fs::read_link(&marker).unwrap(), marker_target);
    assert_eq!(fs::read(&marker_target).unwrap(), b"fixture marker target");
    assert_eq!(counts(&library).await, (0, 0));
    fs::rename(&marker, library.root.join("parked-synthetic-symlink")).unwrap();

    let before = library
        .store
        .exact_content_review(&seed.id, TranscriptOnly)
        .await
        .unwrap()
        .unwrap();
    let revision = library
        .store
        .current_content_audio_revision()
        .await
        .unwrap();
    let first = saved(
        service1
            .save(save(&transcript, ProvisionStorageMarker))
            .await
            .unwrap(),
    );
    assert_eq!(first.id, transcript.key.id);
    assert_eq!(first.revision, 0);
    assert!(marker.is_file());
    assert_eq!(fs::metadata(&marker).unwrap().mode() & 0o777, 0o600);
    let second = saved(service1.save(save(&whole, ExistingOnly)).await.unwrap());
    assert_eq!(second.scope, WholeRecording);
    assert_eq!(
        second.summary.proposed_files,
        first.summary.proposed_files + 1
    );
    assert_eq!(first.summary.preserved_owned_files, 1);

    let row: (i64, Vec<u8>, Vec<u8>) = sqlx::query_as(
        "SELECT format_version, payload, digest FROM content_removal_review_evidence WHERE review_id=?1")
        .bind(first.id.to_string()).fetch_one(&library.pool).await.unwrap();
    assert_eq!(row.0, ContentReviewManifest::FORMAT_VERSION);
    let payload: serde_json::Value = serde_json::from_slice(&row.1).unwrap();
    assert_eq!(payload["stamp"]["recording_id"], seed.id);
    assert!(
        payload["names"][format!("captures/{A}/microphone-raw.caf")]["preserved"]
            .as_bool()
            .unwrap()
    );
    assert_eq!(Sha256::digest(&row.1).as_slice(), row.2);
    let public = serde_json::to_string(&first).unwrap();
    for marker in [
        "payload",
        "sha256",
        "canonical_root",
        "digest",
        "private saved title",
        A,
        &seed.id,
    ] {
        assert!(!public.contains(marker));
    }
    assert_eq!(
        library
            .store
            .exact_content_review(&seed.id, TranscriptOnly)
            .await
            .unwrap()
            .unwrap()
            .stamp,
        before.stamp
    );
    assert_eq!(
        library
            .store
            .current_content_audio_revision()
            .await
            .unwrap(),
        revision
    );

    // Historical retries do not apply newer content evidence to an existing ID.
    library
        .store
        .rename(&seed.id, "new synthetic title")
        .await
        .unwrap();
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let service2 = service(&library, reopened).await;
    let mut replay = save(&transcript, ExistingOnly);
    replay.at_ms += 200;
    assert_eq!(saved(service2.save(replay).await.unwrap()), first);
    assert_eq!(service2.receipt(&transcript).await.unwrap(), first);
    let mut wrong = transcript.clone();
    wrong.key.scope = WholeRecording;
    assert!(matches!(
        service2.save(save(&wrong, ExistingOnly)).await,
        Err(ContentRemovalReviewPersistenceError::RequestConflict)
    ));
    let mut wrong = transcript.clone();
    wrong.key.recording_id = "different-recording".into();
    assert!(matches!(
        service2.receipt(&wrong).await,
        Err(ContentRemovalReviewPersistenceError::RequestConflict)
    ));
    let mut wrong = transcript.clone();
    wrong.library.root_identity.inode += 1;
    assert!(matches!(
        service2.receipt(&wrong).await,
        Err(ContentRemovalReviewPersistenceError::ScopeChanged)
    ));
    let foreign = Library::new().await;
    let mut wrong = transcript.clone();
    wrong.library = selection(&foreign, &seed.id, TranscriptOnly).await.library;
    assert!(matches!(
        service2.save(save(&wrong, ProvisionStorageMarker)).await,
        Err(ContentRemovalReviewPersistenceError::ScopeChanged)
    ));
    assert!(!foreign.root.join("fixture.db.storage-access.lock").exists());
    assert_eq!(counts(&library).await, (2, 2));
}

#[tokio::test]
async fn cancellation_is_revision_aware_and_compatible_with_audio_review() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    let audio = review(&library, &seed).await;
    let selected = selection(&library, &seed.id, WholeRecording).await;
    let service = service(&library, library.store.clone()).await;
    let revision = library
        .store
        .current_content_audio_revision()
        .await
        .unwrap();
    let first = saved(
        service
            .save(save(
                &selected,
                ReviewMarkerProvision::ProvisionStorageMarker,
            ))
            .await
            .unwrap(),
    );
    assert!(matches!(
        service.cancel(cancel(&selected, 1)).await,
        Err(ContentRemovalReviewPersistenceError::StaleRevision { actual: 0 })
    ));
    let (a, b) = tokio::join!(
        service.cancel(cancel(&selected, 0)),
        service.cancel(cancel(&selected, 0))
    );
    let cancelled = a.unwrap();
    assert_eq!(cancelled, b.unwrap());
    assert_eq!(cancelled.created_at_ms, first.created_at_ms);
    assert_eq!(cancelled.revision, 1);
    assert_eq!(cancelled.cancelled_at_ms, Some(NOW + 1));
    assert_eq!(
        saved(
            service
                .save(save(&selected, ReviewMarkerProvision::ExistingOnly))
                .await
                .unwrap()
        ),
        cancelled
    );
    assert!(matches!(
        service.cancel(cancel(&selected, 2)).await,
        Err(ContentRemovalReviewPersistenceError::StaleRevision { actual: 1 })
    ));
    assert_eq!(
        library
            .store
            .current_content_audio_revision()
            .await
            .unwrap(),
        revision
    );
    let audio_after = library
        .store
        .audio_removal_plan(&audio.evidence.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(audio_after.state, AudioRemovalPlanState::Reviewed);
    assert_eq!(audio_after.digest, audio.digest);
    assert_eq!(counts(&library).await, (1, 1));
}

#[tokio::test]
async fn blocked_review_and_evidence_write_failure_leave_no_receipt() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    let marker = library.root.join("fixture.db.storage-access.lock");
    let selected = selection(&library, &seed.id, TranscriptOnly).await;
    let review = service(&library, library.store.clone()).await;
    sqlx::query("INSERT INTO content_protection VALUES (?1, 1)")
        .bind(&seed.id)
        .execute(&library.pool)
        .await
        .unwrap();
    assert!(matches!(
        review
            .save(save(
                &selected,
                ReviewMarkerProvision::ProvisionStorageMarker
            ))
            .await
            .unwrap(),
        SaveContentRemovalReviewOutcome::Blocked(_)
    ));
    assert!(!marker.exists());
    assert_eq!(counts(&library).await, (0, 0));
    sqlx::query("DELETE FROM content_protection WHERE recording_id=?1")
        .bind(&seed.id)
        .execute(&library.pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER fail_fixture_evidence BEFORE INSERT ON content_removal_review_evidence
        BEGIN SELECT RAISE(ABORT, 'fixture evidence failure'); END",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    assert!(matches!(
        review
            .save(save(
                &selected,
                ReviewMarkerProvision::ProvisionStorageMarker
            ))
            .await,
        Err(ContentRemovalReviewPersistenceError::Persistence(_))
    ));
    assert_eq!(counts(&library).await, (0, 0));
    sqlx::query("DROP TRIGGER fail_fixture_evidence")
        .execute(&library.pool)
        .await
        .unwrap();
    assert_eq!(
        saved(
            review
                .save(save(&selected, ReviewMarkerProvision::ExistingOnly))
                .await
                .unwrap()
        )
        .id,
        selected.key.id
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PauseAt {
    /// After finding no saved review under the ID, before planning.
    AfterLookup,
    BeforeWriter,
    AfterInsert,
}

struct Pause {
    at: PauseAt,
    entered: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

/// One injected fault or interleaving at the deletion's writes.
pub(super) enum Fault {
    FailStart,
    FailSettle,
    /// The completing commit happens but reports failure.
    LoseSettleCommit,
    /// Runs once the first completing commit is done.
    AfterSettle(Pin<Box<dyn Future<Output = ()> + Send>>),
}

pub(super) struct PausedStore {
    pub(super) fault: Mutex<Option<Fault>>,
    settling: std::sync::atomic::AtomicBool,
    pub(super) inner: Arc<SqliteStore>,
    pause: Mutex<Option<Pause>>,
    /// Report the next commit as failed although it happened.
    pub(super) lose_commit: std::sync::atomic::AtomicBool,
}

impl PausedStore {
    pub(super) fn new(
        library: &Library,
        at: PauseAt,
    ) -> (Arc<Self>, oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, observed) = oneshot::channel();
        let (release, resume) = oneshot::channel();
        (
            Arc::new(Self {
                inner: library.store.clone(),
                pause: Mutex::new(Some(Pause {
                    at,
                    entered,
                    resume,
                })),
                lose_commit: Default::default(),
                fault: Mutex::new(None),
                settling: Default::default(),
            }),
            observed,
            release,
        )
    }

    pub(super) fn disarm(&self) {
        self.pause.lock().unwrap().take();
    }

    pub(super) async fn pause(&self, at: PauseAt) {
        let pause = {
            let mut pending = self.pause.lock().unwrap();
            if pending.as_ref().is_some_and(|pause| pause.at == at) {
                pending.take()
            } else {
                None
            }
        };
        if let Some(pause) = pause {
            pause.entered.send(()).unwrap();
            pause.resume.await.unwrap();
        }
    }
}

#[async_trait::async_trait]
impl OwnedAudioLibraryBinding for PausedStore {
    async fn matches_audio_removal_library(
        &self,
        scope: &OwnedAudioScope,
    ) -> Result<bool, PersistenceError> {
        self.inner.matches_audio_removal_library(scope).await
    }
}

type Unit = <SqliteStore as ContentRemovalReviewStore>::Unit;

#[async_trait::async_trait]
impl ExactContentReviewStore<Unit> for PausedStore {
    async fn revalidate_content_review(
        &self,
        unit: &mut Unit,
        stamp: &ContentReviewStamp,
    ) -> Result<ContentReviewFreshness, PersistenceError> {
        self.inner.revalidate_content_review(unit, stamp).await
    }
}

#[async_trait::async_trait]
impl ContentRemovalReviewQueries for PausedStore {
    async fn saved_content_removal_review(
        &self,
        id: Uuid,
    ) -> Result<Option<StoredContentRemovalReview>, PersistenceError> {
        let saved = self.inner.saved_content_removal_review(id).await;
        self.pause(PauseAt::AfterLookup).await;
        saved
    }
}

#[async_trait::async_trait]
impl ContentRemovalReviewStore for PausedStore {
    type Unit = Unit;

    async fn begin_content_review_write(&self) -> Result<Unit, PersistenceError> {
        self.pause(PauseAt::BeforeWriter).await;
        self.inner.begin_content_review_write().await
    }

    async fn commit_content_review_write(&self, unit: Unit) -> Result<(), PersistenceError> {
        self.inner.commit_content_review_write(unit).await?;
        if self
            .settling
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            let fault = self.fault.lock().unwrap().take();
            match fault {
                Some(Fault::AfterSettle(then)) => then.await,
                Some(Fault::LoseSettleCommit) => {
                    return Err(PersistenceError::new(std::io::Error::other("synthetic")));
                }
                other => *self.fault.lock().unwrap() = other,
            }
        }
        if self
            .lose_commit
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(PersistenceError::new(std::io::Error::other("synthetic")));
        }
        Ok(())
    }

    async fn content_removal_review_in(
        &self,
        unit: &mut Unit,
        id: Uuid,
    ) -> Result<Option<StoredContentRemovalReview>, PersistenceError> {
        self.inner.content_removal_review_in(unit, id).await
    }

    async fn insert_content_removal_review(
        &self,
        unit: &mut Unit,
        id: Uuid,
        manifest: &ContentReviewManifest,
        summary: &ContentRemovalManifestSummary,
        at_ms: i64,
    ) -> Result<ContentRemovalReviewReceipt, PersistenceError> {
        let result = self
            .inner
            .insert_content_removal_review(unit, id, manifest, summary, at_ms)
            .await?;
        self.pause(PauseAt::AfterInsert).await;
        Ok(result)
    }

    async fn cancel_content_removal_review(
        &self,
        unit: &mut Unit,
        id: Uuid,
        revision: i64,
        at_ms: i64,
    ) -> Result<ContentRemovalReviewCancellation, PersistenceError> {
        self.inner
            .cancel_content_removal_review(unit, id, revision, at_ms)
            .await
    }
}

#[async_trait::async_trait]
impl TranscriptDeletionStore for PausedStore {
    async fn check_transcript_approval(
        &self,
        unit: &mut Unit,
        operation: Uuid,
    ) -> Result<bool, PersistenceError> {
        self.inner.check_transcript_approval(unit, operation).await
    }

    async fn transcript_deletion_in(
        &self,
        unit: &mut Unit,
        operation: Uuid,
    ) -> Result<Option<TranscriptDeletionReceipt>, PersistenceError> {
        self.inner.transcript_deletion_in(unit, operation).await
    }

    async fn start_transcript_deletion(
        &self,
        unit: &mut Unit,
        operation: Uuid,
        at_ms: i64,
        library_identity: &str,
    ) -> Result<bool, PersistenceError> {
        if matches!(*self.fault.lock().unwrap(), Some(Fault::FailStart)) {
            return Err(PersistenceError::new(std::io::Error::other("synthetic")));
        }
        self.inner
            .start_transcript_deletion(unit, operation, at_ms, library_identity)
            .await
    }

    async fn settle_transcript_deletion(
        &self,
        unit: &mut Unit,
        operation: Uuid,
        cleanup: &std::collections::BTreeSet<String>,
        at_ms: i64,
    ) -> Result<bool, PersistenceError> {
        if matches!(*self.fault.lock().unwrap(), Some(Fault::FailSettle)) {
            return Err(PersistenceError::new(std::io::Error::other("synthetic")));
        }
        self.settling
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner
            .settle_transcript_deletion(unit, operation, cleanup, at_ms)
            .await
    }

    async fn live_transcript_deletion(
        &self,
        recording: &str,
        scope: ContentInventoryScope,
    ) -> Result<Option<LiveTranscriptDeletion>, PersistenceError> {
        self.inner.live_transcript_deletion(recording, scope).await
    }
}

#[tokio::test]
async fn stale_exact_evidence_and_replaced_guard_fail_closed_inside_writer() {
    use ReviewMarkerProvision::ExistingOnly;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let selected = selection(&library, &seed.id, TranscriptOnly).await;
    let (store, entered, resume) = PausedStore::new(&library, PauseAt::BeforeWriter);
    let worker = service(&library, store).await;
    let request = save(&selected, ExistingOnly);
    let handle = tokio::spawn(async move { worker.save(request).await });
    entered.await.unwrap();
    let cancelling = service(&library, library.store.clone()).await;
    assert!(matches!(
        cancelling.cancel(cancel(&selected, 0)).await,
        Err(ContentRemovalReviewPersistenceError::NotFound)
    ));
    let revision = library
        .store
        .current_content_audio_revision()
        .await
        .unwrap();
    sqlx::query("UPDATE recordings SET generated_title='stale synthetic title' WHERE id=?1")
        .bind(&seed.id)
        .execute(&library.pool)
        .await
        .unwrap();
    assert_eq!(
        library
            .store
            .current_content_audio_revision()
            .await
            .unwrap(),
        revision
    );
    resume.send(()).unwrap();
    assert!(matches!(
        handle.await.unwrap(),
        Err(ContentRemovalReviewPersistenceError::StaleEvidence)
    ));
    assert_eq!(counts(&library).await, (0, 0));

    let (store, entered, resume) = PausedStore::new(&library, PauseAt::AfterInsert);
    let worker = service(&library, store).await;
    let request = save(&selected, ExistingOnly);
    let handle = tokio::spawn(async move { worker.save(request).await });
    entered.await.unwrap();
    let marker = library.root.join("fixture.db.storage-access.lock");
    fs::rename(&marker, library.root.join("parked-synthetic-marker")).unwrap();
    fs::write(&marker, b"replacement synthetic marker").unwrap();
    resume.send(()).unwrap();
    assert!(matches!(
        handle.await.unwrap(),
        Err(ContentRemovalReviewPersistenceError::OwnershipChanged)
    ));
    assert_eq!(counts(&library).await, (0, 0));
}

#[tokio::test]
async fn disconnect_during_write_and_cancel_race_preserve_a_single_receipt() {
    use ReviewMarkerProvision::ExistingOnly;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    let gate = gate(&library).await;
    let selected = selection(&library, &seed.id, WholeRecording).await;
    let (store, entered, resume) = PausedStore::new(&library, PauseAt::AfterInsert);
    let worker = service(&library, store).await;
    let request = save(&selected, ExistingOnly);
    let caller = tokio::spawn(async move { worker.save(request).await });
    entered.await.unwrap();
    caller.abort();
    assert!(gate.acquire(false).await.is_err());
    let worker = service(&library, library.store.clone()).await;
    assert!(matches!(
        worker.receipt(&selected).await,
        Err(ContentRemovalReviewPersistenceError::NotFound)
    ));
    let request = cancel(&selected, 0);
    let cancelling = tokio::spawn(async move { worker.cancel(request).await });
    resume.send(()).unwrap();
    let cancelled = cancelling.await.unwrap().unwrap();
    assert_eq!(cancelled.revision, 1);
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let worker = service(&library, reopened).await;
    assert_eq!(worker.receipt(&selected).await.unwrap(), cancelled);
    assert_eq!(
        saved(worker.save(save(&selected, ExistingOnly)).await.unwrap()),
        cancelled
    );
    assert_eq!(counts(&library).await, (1, 1));
}

#[tokio::test]
async fn populated_0022_upgrade_and_long_review_keep_existing_content_and_audio_receipts() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let database = root.join("fixture.db");
    create_empty(&database).await.unwrap();
    let pool = open_existing(&database).await.unwrap();
    Migrator {
        migrations: Cow::Owned(
            sqlx::migrate!("./migrations")
                .iter()
                .filter(|m| m.version <= 22)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    let store = Arc::new(SqliteStore::new(pool.clone()));
    let library = Library {
        _directory: directory,
        root,
        database,
        pool,
        store,
    };
    let text = vec!["private long-window synthetic transcript"; 1602];
    let seed = library.seed(A, None, &text).await;
    captured_sidecars(&library, &seed, A);
    // Use a schema-0022 receipt. The current review queries require tables
    // from subsequent releases and cannot run against a pre-upgrade database.
    use jesinia_application::storage::content::removal::{
        AudioRemovalEvidence, AudioRemovalIntent, AudioRemovalPlan, AudioRemovalPlanWrites,
        InsertAudioRemovalPlan, ReviewedOwnedAudioTrack,
    };
    let generation = library
        .store
        .current_content_audio_revision()
        .await
        .unwrap();
    let key = selection(&library, &seed.id, TranscriptOnly).await;
    let (revision, candidate_id): (i64, String) = sqlx::query_as(
        "SELECT s.revision, json_extract(r.data, '$.configuration.transcript_candidate.candidate_id')
         FROM transcript_state s JOIN runs r ON r.recording_id = s.recording_id
         WHERE r.id = ?",
    )
    .bind(&seed.run)
    .fetch_one(&library.pool)
    .await
    .unwrap();
    let metadata = fs::metadata(&seed.path).unwrap();
    let evidence = AudioRemovalEvidence {
        id: Uuid::new_v4().to_string(),
        intent: AudioRemovalIntent::ManualRemoveRecordingAudio,
        scope: key.library,
        recording_id: seed.id.clone(),
        revision: generation,
        reviewed_at_ms: NOW,
        work: ContentWorkEvidence::VerifiedTranscription {
            candidate_id,
            run_ids: vec![seed.run.clone()],
        },
        current_revision: Some(revision),
        processing_run_ids: vec![seed.run.clone()],
        tracks: vec![ReviewedOwnedAudioTrack {
            track_id: seed.track.clone(),
            saved_path: seed.path.to_str().unwrap().into(),
            identity: AudioPhysicalKey {
                device: metadata.dev(),
                inode: metadata.ino(),
            },
            logical_bytes: metadata.len(),
            allocated_bytes: metadata.blocks() * 512,
            modified_ns: i128::from(metadata.mtime()) * 1_000_000_000
                + i128::from(metadata.mtime_nsec()),
            changed_ns: i128::from(metadata.ctime()) * 1_000_000_000
                + i128::from(metadata.ctime_nsec()),
            sha256: LocalAudioIdentity
                .identify(&seed.path)
                .await
                .unwrap()
                .sha256,
        }],
    };
    let audio = AudioRemovalPlan {
        digest: evidence.computed_digest().unwrap(),
        evidence,
        state: AudioRemovalPlanState::Reviewed,
    };
    assert!(matches!(
        library
            .store
            .insert_audio_removal_plan(&audio)
            .await
            .unwrap(),
        InsertAudioRemovalPlan::Inserted
    ));
    assert!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM content_removal_reviews")
            .fetch_one(&library.pool)
            .await
            .is_err()
    );
    migrate(&library.database).await.unwrap();
    assert_eq!(
        jesinia_database::verify(&library.database).await.unwrap()["schema_version"],
        29
    );
    gate(&library).await;
    assert_eq!(
        library
            .store
            .audio_removal_plan(&audio.evidence.id)
            .await
            .unwrap()
            .unwrap()
            .digest,
        audio.digest
    );
    let selected = selection(&library, &seed.id, TranscriptOnly).await;
    let worker = service(&library, library.store.clone()).await;
    let started = Instant::now();
    let receipt = saved(
        worker
            .save(save(&selected, ReviewMarkerProvision::ExistingOnly))
            .await
            .unwrap(),
    );
    let review_ms = started.elapsed().as_millis();
    let payload: Vec<u8> = sqlx::query_scalar(
        "SELECT payload FROM content_removal_review_evidence WHERE review_id=?1",
    )
    .bind(receipt.id.to_string())
    .fetch_one(&library.pool)
    .await
    .unwrap();
    let evidence: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(evidence["database"]["transcript"]["segments"], 1602);
    assert_eq!(
        library
            .store
            .current_content_audio_revision()
            .await
            .unwrap(),
        generation
    );
    let started = Instant::now();
    assert_eq!(
        saved(
            worker
                .save(save(&selected, ReviewMarkerProvision::ExistingOnly))
                .await
                .unwrap()
        ),
        receipt
    );
    eprintln!(
        "populated 0022 upgrade and 1602-segment review: {review_ms} ms, {} payload bytes, replay {} ms",
        payload.len(),
        started.elapsed().as_millis()
    );
    assert!(seed.path.is_file());
    assert_eq!(counts(&library).await, (1, 1));
}
