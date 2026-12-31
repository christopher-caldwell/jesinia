use super::{
    capture_source_inventory::captured_sidecars,
    durable_content_removal_review::{PauseAt, PausedStore, service},
    exact_owned_files::adapter,
    *,
};
use jesinia_application::{
    LibraryQueries, PersistenceError, RecordingDetail,
    recording_work::{RecordingWorkAccess, RecordingWorkOwnership},
    storage::content::{
        capture_inventory::CaptureInventoryStatus,
        inventory::{ContentInventoryScope, InventoryDependency},
        removal::OwnedAudioScopeInspection,
        removal_review::*,
    },
};
use std::sync::Mutex;
use uuid::Uuid;

pub(super) fn token(cancelled: bool) -> BulkDeletionCancellation {
    let token = BulkDeletionCancellation::default();
    if cancelled {
        token.cancel();
    }
    token
}

/// Recordings numbered for synthetic sessions.
pub(super) fn session(index: usize) -> String {
    format!("8f174101-6819-4a71-848f-b763460462{index:02}")
}

type Hook = Box<dyn FnMut(&str, &mut Option<RecordingDetail>) -> bool + Send>;

/// Runs a hook on each record read, to change things between review steps.
struct Records {
    store: Arc<SqliteStore>,
    hook: Mutex<Hook>,
}

#[async_trait::async_trait]
impl LibraryQueries for Records {
    async fn list(&self, search: Option<&str>) -> Result<Vec<Recording>, PersistenceError> {
        self.store.list(search).await
    }
    async fn detail(&self, id: &str) -> Result<Option<RecordingDetail>, PersistenceError> {
        let mut detail = self.store.detail(id).await?;
        if !(self.hook.lock().unwrap())(id, &mut detail) {
            return Err(PersistenceError::new(std::io::Error::other("synthetic")));
        }
        Ok(detail)
    }
}

pub(super) async fn bulk(
    library: &Library,
    hook: impl FnMut(&str, &mut Option<RecordingDetail>) -> bool + Send + 'static,
) -> BulkDeletionReviewService<SqliteStore> {
    BulkDeletionReviewService::new(
        Arc::new(Records {
            store: library.store.clone(),
            hook: Mutex::new(Box::new(hook)),
        }),
        service(library, library.store.clone()).await,
    )
}

pub(super) async fn native(library: &Library, index: usize) -> Seed {
    let session = session(index);
    let seed = library.seed(&session, None, &TEXT).await;
    captured_sidecars(library, &seed, &session);
    seed
}

pub(super) async fn request(library: &Library, id: &str) -> BulkDeletionRequest {
    BulkDeletionRequest {
        selected: library.store.detail(id).await.unwrap().unwrap().recording,
        review_id: Uuid::new_v4(),
        operation_id: Uuid::new_v4(),
    }
}

pub(super) async fn scope(
    library: &Library,
) -> jesinia_application::storage::content::removal::OwnedAudioScope {
    LocalStorageInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    }
    .owned_audio_scope()
    .await
    .unwrap()
}

/// (reviews, cancelled reviews, intents, deletions)
pub(super) async fn counts(library: &Library) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM content_removal_reviews),
        (SELECT count(*) FROM content_removal_reviews WHERE cancelled_at_ms IS NOT NULL),
        (SELECT count(*) FROM content_removal_intents),
        (SELECT count(*) FROM transcript_deletions)",
    )
    .fetch_one(&library.pool)
    .await
    .unwrap()
}

fn blocker(review: &BulkDeletionReview, index: usize) -> &BulkDeletionBlocker {
    match review.items()[index].state() {
        BulkDeletionState::Blocked(blocker) => blocker,
        BulkDeletionState::Ready(_) => panic!("item {index} was not blocked"),
    }
}

#[tokio::test]
async fn bulk_review_binds_each_recording_and_cancels_without_preparing_anything() {
    let library = Library::new().await;
    let first = native(&library, 1).await;
    let second = native(&library, 2).await;
    let untouched = native(&library, 3).await;
    let requests = vec![
        request(&library, &second.id).await,
        request(&library, &first.id).await,
    ];
    assert_eq!(
        requests[0].selected.source_title,
        requests[1].selected.source_title
    );
    let service = bulk(&library, |_, _| true).await;
    let review = service
        .review(
            requests.clone(),
            scope(&library).await,
            NOW,
            &BulkDeletionCancellation::default(),
        )
        .await
        .unwrap();
    assert!(review.fully_reviewed());
    for (item, request) in review.items().iter().zip(&requests) {
        assert_eq!(item.request().selected, request.selected);
        let BulkDeletionState::Ready(receipt) = item.state() else {
            panic!("expected a saved review: {:?}", item.state());
        };
        assert_eq!(receipt.id, request.review_id);
        assert_eq!(receipt.revision, 0);
        assert_eq!(receipt.scope, ContentInventoryScope::WholeRecording);
        assert!(receipt.summary.proposed_files > 0);
        assert_eq!(receipt.summary.proposed_audio_files, 1);
    }
    assert_eq!(counts(&library).await, (2, 0, 0, 0));
    for seed in [&first, &second, &untouched] {
        assert!(seed.path.is_file());
    }
    for _ in 0..2 {
        assert_eq!(
            service.cancel(&review, NOW + 1).await,
            [
                BulkDeletionRetirement::Cancelled,
                BulkDeletionRetirement::Cancelled
            ]
        );
    }
    assert_eq!(counts(&library).await, (2, 2, 0, 0));
    // Reusing a cancelled review ID cannot pass as a fresh review.
    let replay = service
        .review(
            requests,
            scope(&library).await,
            NOW + 2,
            &BulkDeletionCancellation::default(),
        )
        .await
        .unwrap();
    assert_eq!(blocker(&replay, 0), &BulkDeletionBlocker::ReviewCancelled);
    assert!(!replay.fully_reviewed());
}

#[tokio::test]
async fn every_blocked_recording_is_reported_beside_the_ready_ones() {
    let library = Library::new().await;
    let mut seeds = Vec::new();
    for index in 1..=11 {
        seeds.push(native(&library, index).await);
    }
    let [
        ready,
        protected,
        voice,
        shared,
        missing_audio,
        gone,
        renamed,
        pending,
        busy,
        external,
        processing,
    ] = &seeds[..]
    else {
        unreachable!()
    };
    let mut requests = Vec::new();
    for seed in &seeds {
        requests.push(request(&library, &seed.id).await);
    }

    sqlx::query(
        "UPDATE recordings SET source_key = 'fixture:outside', source_kind = 'file' WHERE id = ?",
    )
    .bind(&external.id)
    .execute(&library.pool)
    .await
    .unwrap();
    requests[9] = request(&library, &external.id).await;
    library
        .store
        .set_content_protection(&SetContentProtectionInput {
            recording_id: protected.id.clone(),
            keep_indefinitely: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    library.profile().await;
    library.enroll(voice).await;
    fs::hard_link(&shared.path, library.root.join("shared-elsewhere.caf")).unwrap();
    fs::remove_file(&missing_audio.path).unwrap();
    requests[5].selected.id = "recording-that-is-not-there".into();
    library
        .store
        .rename(&renamed.id, "renamed after selection")
        .await
        .unwrap();
    // An earlier deletion, reserved and left pending by another request.
    let removal = service(&library, library.store.clone()).await;
    let earlier = content_deletion_selection(
        pending.id.clone(),
        scope(&library).await,
        Uuid::new_v4(),
        Uuid::new_v4(),
        0,
        ContentInventoryScope::WholeRecording,
    );
    removal
        .save(SaveContentRemovalReviewInput {
            selection: earlier.review.clone(),
            markers: ReviewMarkerProvision::ProvisionStorageMarker,
            at_ms: NOW,
        })
        .await
        .unwrap();
    removal
        .confirm(ConfirmContentRemovalInput {
            selection: earlier.clone(),
            at_ms: NOW,
        })
        .await
        .unwrap();
    sqlx::query("UPDATE runs SET status = 'running' WHERE id = ?")
        .bind(&processing.run)
        .execute(&library.pool)
        .await
        .unwrap();
    let owner = adapter(&library);
    let lease = owner
        .try_acquire(&busy.id, RecordingWorkAccess::Shared)
        .await
        .unwrap()
        .unwrap();

    let service = bulk(&library, |_, _| true).await;
    let review = service
        .review(
            requests,
            scope(&library).await,
            NOW + 1,
            &BulkDeletionCancellation::default(),
        )
        .await
        .unwrap();
    drop(lease);
    assert_eq!(review.items().len(), 11);
    assert!(!review.fully_reviewed());
    assert!(matches!(
        review.items()[0].state(),
        BulkDeletionState::Ready(_)
    ));
    for (index, item) in review.items().iter().enumerate() {
        println!("{index}: {:?}", item.state());
    }
    use BulkDeletionBlocker::*;
    use ContentRemovalReviewBlocker::*;
    let has = |index: usize, expected: ContentRemovalReviewBlocker| {
        let Review(blockers) = blocker(&review, index) else {
            panic!("{index}: {:?}", blocker(&review, index));
        };
        assert!(blockers.contains(&expected), "{index}: {blockers:?}");
    };
    has(1, Dependency(InventoryDependency::RecordingProtection));
    has(2, Dependency(InventoryDependency::LinkedEnrollment));
    // A second hard link leaves the capture incomplete.
    has(3, SourceCoverage(CaptureInventoryStatus::Observed));
    has(4, SourceCoverage(CaptureInventoryStatus::Observed));
    assert_eq!(blocker(&review, 5), &NotFound);
    assert_eq!(blocker(&review, 6), &Changed);
    assert_eq!(
        blocker(&review, 7),
        &UnfinishedDeletion {
            scope: ContentInventoryScope::WholeRecording,
            operation_id: earlier.operation_id,
        }
    );
    assert_eq!(blocker(&review, 8), &ActiveWork);
    assert_eq!(blocker(&review, 9), &Unsupported);
    assert!(matches!(blocker(&review, 10), Review(_)));

    // Only this review's ready receipt exists to retire. The earlier pending
    // deletion is left as it was.
    let outcomes = service.cancel(&review, NOW + 2).await;
    assert_eq!(outcomes[0], BulkDeletionRetirement::Cancelled);
    assert!(
        outcomes[1..]
            .iter()
            .all(|outcome| *outcome == BulkDeletionRetirement::NothingSaved),
        "{outcomes:?}"
    );
    assert_eq!(counts(&library).await, (2, 1, 1, 0));
    assert!(ready.path.is_file() && gone.path.is_file());
}

#[tokio::test]
async fn cancellation_and_partial_failures_retire_saved_reviews() {
    let library = Library::new().await;
    let mut ids = Vec::new();
    for index in 1..=3 {
        ids.push(native(&library, index).await.id);
    }
    let mut requests = Vec::new();
    for id in &ids {
        requests.push(request(&library, id).await);
    }
    let library_scope = scope(&library).await;

    // Invalid sets are refused whole, before any review.
    let service = bulk(&library, |_, _| true).await;
    let mut duplicate_id = requests.clone();
    duplicate_id[1].review_id = duplicate_id[0].review_id;
    let mut nil = requests.clone();
    nil[0].operation_id = Uuid::nil();
    for invalid in [
        vec![],
        vec![requests[0].clone(), requests[0].clone()],
        duplicate_id,
        nil,
    ] {
        assert!(matches!(
            service
                .review(
                    invalid,
                    library_scope.clone(),
                    NOW,
                    &BulkDeletionCancellation::default()
                )
                .await,
            Err(BulkDeletionError::Invalid(_))
        ));
    }
    assert_eq!(counts(&library).await, (0, 0, 0, 0));

    // Cancelling while the second is read keeps the third from being reviewed.
    let cancel = Arc::new(BulkDeletionCancellation::default());
    let (flag, second) = (cancel.clone(), ids[1].clone());
    let service = bulk(&library, move |id, _| {
        if id == second {
            flag.cancel();
        }
        true
    })
    .await;
    let review = service
        .review(requests.clone(), library_scope.clone(), NOW, &cancel)
        .await
        .unwrap();
    assert!(review.cancelled() && !review.fully_reviewed());
    assert_eq!(blocker(&review, 2), &BulkDeletionBlocker::NotReviewed);
    assert_eq!(counts(&library).await, (2, 2, 0, 0));

    // One unreadable record, and one that changes after its receipt is saved.
    let (failing, changing) = (ids[0].clone(), ids[1].clone());
    let mut reads = 0;
    let service = bulk(&library, move |id, detail| {
        if id == changing {
            reads += 1;
            if reads > 1 {
                detail.as_mut().unwrap().recording.duration_ms = Some(2);
            }
        }
        id != failing
    })
    .await;
    let mut fresh = Vec::new();
    for id in &ids {
        fresh.push(request(&library, id).await);
    }
    let review = service
        .review(
            fresh,
            library_scope,
            NOW + 1,
            &BulkDeletionCancellation::default(),
        )
        .await
        .unwrap();
    assert!(matches!(
        blocker(&review, 0),
        BulkDeletionBlocker::Failed(_)
    ));
    assert_eq!(blocker(&review, 1), &BulkDeletionBlocker::Changed);
    assert!(matches!(
        review.items()[2].state(),
        BulkDeletionState::Ready(_)
    ));
    assert_eq!(counts(&library).await, (4, 3, 0, 0));
}

#[tokio::test]
async fn deleting_one_recording_makes_the_other_reviews_stale() {
    let library = Library::new().await;
    let first = native(&library, 1).await;
    let second = native(&library, 2).await;
    let service = bulk(&library, |_, _| true).await;
    let requests = vec![
        request(&library, &first.id).await,
        request(&library, &second.id).await,
    ];
    let review = service
        .review(
            requests,
            scope(&library).await,
            NOW,
            &BulkDeletionCancellation::default(),
        )
        .await
        .unwrap();
    assert!(review.fully_reviewed());
    // Confirmation here only checks what the next slice can rely on.
    let removal =
        super::durable_content_removal_review::service(&library, library.store.clone()).await;
    let selected = |request: &BulkDeletionRequest| {
        content_deletion_selection(
            request.selected.id.clone(),
            review.library().clone(),
            request.review_id,
            request.operation_id,
            0,
            ContentInventoryScope::WholeRecording,
        )
    };
    let [one, two] = review.items() else {
        unreachable!()
    };
    assert!(matches!(
        removal
            .delete_content(selected(one.request()), NOW + 1)
            .await,
        Ok(DeleteTranscriptOutcome::Deleted(_))
    ));
    assert!(matches!(
        removal
            .delete_content(selected(two.request()), NOW + 2)
            .await,
        Err(DeleteTranscriptError::Intent(
            ContentRemovalIntentError::ChangedProof
        ))
    ));
    assert!(!first.path.exists() && second.path.is_file());
    assert!(
        removal
            .live_content_deletion(
                &second.id,
                review.library(),
                ContentInventoryScope::WholeRecording
            )
            .await
            .unwrap()
            .is_none()
    );

    // A fresh review of the remaining recording is confirmable.
    let again = service
        .review(
            vec![request(&library, &second.id).await],
            scope(&library).await,
            NOW + 3,
            &BulkDeletionCancellation::default(),
        )
        .await
        .unwrap();
    assert!(again.fully_reviewed());
    assert!(matches!(
        removal
            .delete_content(selected(again.items()[0].request()), NOW + 4)
            .await,
        Ok(DeleteTranscriptOutcome::Deleted(_))
    ));
    assert!(!second.path.exists());
}

pub(super) async fn bulk_over(
    library: &Library,
    store: Arc<PausedStore>,
) -> BulkDeletionReviewService<PausedStore> {
    BulkDeletionReviewService::new(library.store.clone(), service(library, store).await)
}

async fn live(library: &Library, review: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT count(*) = 1 FROM content_removal_reviews
        WHERE id = ? AND cancelled_at_ms IS NULL",
    )
    .bind(review.to_string())
    .fetch_one(&library.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_batch_that_loses_a_same_id_save_race_can_neither_carry_nor_cancel() {
    let library = Library::new().await;
    let seed = native(&library, 1).await;
    let requests = vec![request(&library, &seed.id).await];
    let library_scope = scope(&library).await;

    // The loser finds nothing under the ID, then waits while the winner saves.
    let (store, entered, resume) = PausedStore::new(&library, PauseAt::AfterLookup);
    let loser = Arc::new(bulk_over(&library, store).await);
    let (worker, set, at) = (loser.clone(), requests.clone(), library_scope.clone());
    let pending = tokio::spawn(async move {
        worker
            .review(set, at, NOW, &BulkDeletionCancellation::default())
            .await
            .unwrap()
    });
    entered.await.unwrap();
    let winner = bulk(&library, |_, _| true).await;
    let won = winner
        .review(
            requests.clone(),
            library_scope,
            NOW,
            &BulkDeletionCancellation::default(),
        )
        .await
        .unwrap();
    assert!(won.fully_reviewed());
    resume.send(()).unwrap();
    let lost = pending.await.unwrap();

    assert_eq!(blocker(&lost, 0), &BulkDeletionBlocker::ReviewReused);
    assert!(matches!(
        loser
            .carry_approval(&lost, &seed.id, Uuid::new_v4(), NOW + 1)
            .await,
        Err(CarryRefusal::NotApproved)
    ));
    assert_eq!(
        loser.cancel(&lost, NOW + 1).await,
        [BulkDeletionRetirement::NothingSaved]
    );
    assert!(live(&library, requests[0].review_id).await);
    assert!(
        winner
            .carry_approval(&won, &seed.id, Uuid::new_v4(), NOW + 1)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_save_with_an_unknown_outcome_is_never_cancelled() {
    let library = Library::new().await;
    let seed = native(&library, 1).await;
    let requests = vec![request(&library, &seed.id).await];
    let (store, _entered, _resume) = PausedStore::new(&library, PauseAt::AfterInsert);
    // Only the commit is faulted.
    store.disarm();
    store
        .lose_commit
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let service = bulk_over(&library, store).await;
    let review = service
        .review(
            requests.clone(),
            scope(&library).await,
            NOW,
            &BulkDeletionCancellation::default(),
        )
        .await
        .unwrap();
    assert!(matches!(
        blocker(&review, 0),
        BulkDeletionBlocker::Failed(_)
    ));
    assert!(matches!(
        service.cancel(&review, NOW + 1).await[..],
        [BulkDeletionRetirement::Left(_)]
    ));
    // It did commit. It stays, inert, with nothing confirmed or erased.
    assert_eq!(counts(&library).await, (1, 0, 0, 0));
    assert!(live(&library, requests[0].review_id).await);
    assert!(seed.path.is_file());
}
