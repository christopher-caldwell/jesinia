use super::{
    bulk_content_removal_review::{bulk, bulk_over, counts, native, request, scope, token},
    durable_content_removal_review::{Fault, PauseAt, PausedStore, service},
    *,
};
use jesinia_application::storage::content::{
    capture_inventory::CaptureInventoryStatus, inventory::ContentInventoryScope::WholeRecording,
    removal_review::*,
};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

async fn approve<S: TranscriptDeletionStore + 'static>(
    library: &Library,
    service: &BulkDeletionReviewService<S>,
    seeds: &[&Seed],
) -> BulkDeletionReview {
    let mut requests = Vec::new();
    for seed in seeds {
        requests.push(request(library, &seed.id).await);
    }
    let review = service
        .review(
            requests,
            scope(library).await,
            NOW,
            &BulkDeletionCancellation::default(),
        )
        .await
        .unwrap();
    assert!(review.fully_reviewed());
    review
}

fn confirm(approval: &BulkDeletionReview) -> BulkDeletionConfirmation {
    BulkDeletionConfirmation {
        confirmed: true,
        library: approval.library().clone(),
        shown: approval
            .items()
            .iter()
            .map(|item| item.request().clone())
            .collect(),
    }
}

async fn run<S: TranscriptDeletionStore + 'static>(
    service: &BulkDeletionReviewService<S>,
    approval: BulkDeletionReview,
    cancel: &BulkDeletionCancellation,
) -> BulkDeletionReport {
    let confirmation = confirm(&approval);
    service
        .execute(approval, confirmation, NOW + 1, cancel)
        .await
        .unwrap()
}

fn shape(report: &BulkDeletionReport) -> Vec<&'static str> {
    report
        .items
        .iter()
        .map(|item| match item.outcome {
            BulkDeletionOutcome::Completed(_) => "completed",
            BulkDeletionOutcome::Failed(_) => "failed",
            BulkDeletionOutcome::NeedsRecovery { .. } => "recovery",
            BulkDeletionOutcome::Untouched => "untouched",
        })
        .collect()
}

fn failure(report: &BulkDeletionReport, index: usize) -> &BulkDeletionFailure {
    match &report.items[index].outcome {
        BulkDeletionOutcome::Failed(failure) => failure,
        _ => panic!("item {index} did not fail"),
    }
}

/// Receipts that are neither cancelled nor used by a deletion.
async fn loose(library: &Library) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM content_removal_reviews r WHERE r.cancelled_at_ms IS NULL
        AND NOT EXISTS (SELECT 1 FROM content_removal_intents i WHERE i.review_id = r.id)",
    )
    .fetch_one(&library.pool)
    .await
    .unwrap()
}

async fn three(library: &Library) -> [Seed; 3] {
    [
        native(library, 1).await,
        native(library, 2).await,
        native(library, 3).await,
    ]
}

/// Replaces the audio with different bytes of the same length.
fn replace(seed: &Seed) {
    let mut bytes = fs::read(&seed.path).unwrap();
    bytes[0] ^= 1;
    let twin = seed.path.with_extension("twin");
    fs::write(&twin, bytes).unwrap();
    fs::rename(&twin, &seed.path).unwrap();
}

#[tokio::test]
async fn bulk_execution_deletes_the_confirmed_set_and_nothing_else() {
    let library = Library::new().await;
    let [first, second, third] = &three(&library).await;
    let other = native(&library, 4).await;
    let stray = library.root.join("unrelated.txt");
    let loose_capture = library.root.join("captures/unrelated.txt");
    fs::write(&stray, b"keep").unwrap();
    fs::write(&loose_capture, b"keep").unwrap();
    let service = bulk(&library, |_, _| true).await;
    let approval = approve(&library, &service, &[first, second, third]).await;
    let used = approval.items()[0].request().operation_id;

    let report = run(&service, approval, &BulkDeletionCancellation::default()).await;
    assert_eq!(shape(&report), ["completed"; 3]);
    assert!(!report.cancelled && report.unretired.is_empty());
    for seed in [first, second, third] {
        assert!(!seed.path.exists());
    }
    assert!(other.path.is_file());
    assert_eq!(fs::read(&stray).unwrap(), b"keep");
    assert_eq!(fs::read(&loose_capture).unwrap(), b"keep");
    // Deleting a recording removes its receipts and intent with it.
    assert_eq!(counts(&library).await, (0, 0, 0, 3));
    assert_eq!(loose(&library).await, 0);

    // A used operation ID cannot authorize another recording.
    let mut reused = request(&library, &other.id).await;
    reused.operation_id = used;
    let approval = service
        .review(
            vec![reused],
            scope(&library).await,
            NOW,
            &BulkDeletionCancellation::default(),
        )
        .await
        .unwrap();
    let confirmation = confirm(&approval);
    assert!(matches!(
        service
            .execute(
                approval,
                confirmation,
                NOW + 1,
                &BulkDeletionCancellation::default()
            )
            .await,
        Err(BulkExecutionRefusal::OperationUsed { .. })
    ));
    assert!(other.path.is_file());
    assert_eq!(loose(&library).await, 0);
}

#[tokio::test]
async fn bulk_execution_refuses_the_whole_set_before_anything_starts() {
    let library = Library::new().await;
    let [first, second, third] = &three(&library).await;
    let service = bulk(&library, |_, _| true).await;
    let go = BulkDeletionCancellation::default();
    for case in 0..8 {
        let approval = if case == 4 {
            let mut requests = Vec::new();
            for seed in [first, second] {
                requests.push(request(&library, &seed.id).await);
            }
            service
                .review(requests, scope(&library).await, NOW, &token(true))
                .await
                .unwrap()
        } else {
            approve(&library, &service, &[first, second]).await
        };
        let mut confirmation = confirm(&approval);
        match case {
            0 => confirmation.confirmed = false,
            1 => confirmation.library.canonical_root.push_str("-elsewhere"),
            2 => confirmation.shown.reverse(),
            3 => confirmation.shown.truncate(1),
            5 => {
                service.cancel(&approval, NOW).await;
            }
            6 => {
                library.store.rename(&second.id, "renamed").await.unwrap();
            }
            7 => replace(second),
            _ => {}
        }
        let refusal = service
            .execute(approval, confirmation, NOW + 1, &go)
            .await
            .err()
            .unwrap();
        use BulkExecutionRefusal::*;
        let expected = match (case, &refusal) {
            (0, NotConfirmed) | (1..=3, Mismatched) | (4, NotFullyReviewed) => true,
            (5, Item { reason, .. }) => *reason == CarryRefusal::ReceiptChanged,
            (6, Item { reason, .. }) => {
                *reason == CarryRefusal::Recording(BulkDeletionBlocker::Changed)
            }
            // Every earlier recording also sees the replaced file.
            (7, Item { reason, .. }) => *reason == CarryRefusal::LibraryChanged,
            _ => false,
        };
        assert!(expected, "case {case}: {refusal:?}");
        let (_, _, intents, deletions) = counts(&library).await;
        assert_eq!((intents, deletions, loose(&library).await), (0, 0, 0));
        assert!(first.path.is_file() && second.path.is_file() && third.path.is_file());
    }
}

#[tokio::test]
async fn bulk_execution_stops_at_a_recording_replaced_partway() {
    let library = Library::new().await;
    let [first, second, third] = &three(&library).await;
    let (gone, id, target) = (first.path.clone(), second.id.clone(), second.path.clone());
    let mut replaced = false;
    let service = bulk(&library, move |read, _| {
        if read == id && !gone.exists() && !replaced {
            replaced = true;
            let mut bytes = fs::read(&target).unwrap();
            bytes[0] ^= 1;
            fs::write(&target, bytes).unwrap();
        }
        true
    })
    .await;
    let approval = approve(&library, &service, &[first, second, third]).await;
    let report = run(&service, approval, &BulkDeletionCancellation::default()).await;
    assert_eq!(shape(&report), ["completed", "failed", "untouched"]);
    assert_eq!(
        failure(&report, 1),
        // Its recorded digest no longer matches.
        &BulkDeletionFailure::Approval(CarryRefusal::Blocked(vec![
            ContentRemovalReviewBlocker::SourceCoverage(CaptureInventoryStatus::Observed)
        ]))
    );
    assert!(!first.path.exists() && second.path.is_file() && third.path.is_file());
    assert_eq!(counts(&library).await.3, 1);
    assert_eq!(loose(&library).await, 0);
}

#[tokio::test]
async fn bulk_execution_honors_cancellation_before_dispatch() {
    // Before the first, after the second is carried, and between items.
    for case in 0..3 {
        let library = Library::new().await;
        let [first, second, third] = &three(&library).await;
        let cancel = Arc::new(BulkDeletionCancellation::default());
        let report = if case == 2 {
            let (store, _entered, _resume) = PausedStore::new(&library, PauseAt::BeforeWriter);
            store.disarm();
            let flag = cancel.clone();
            *store.fault.lock().unwrap() = Some(Fault::AfterSettle(Box::pin(async move {
                flag.cancel();
            })));
            let service = bulk_over(&library, store).await;
            let approval = approve(&library, &service, &[first, second, third]).await;
            run(&service, approval, &cancel).await
        } else {
            let (flag, gone, id) = (cancel.clone(), first.path.clone(), second.id.clone());
            let service = bulk(&library, move |read, _| {
                if read == id && !gone.exists() {
                    flag.cancel();
                }
                true
            })
            .await;
            let approval = approve(&library, &service, &[first, second, third]).await;
            if case == 0 {
                cancel.cancel();
            }
            run(&service, approval, &cancel).await
        };
        assert!(report.cancelled, "case {case}");
        let done = if case == 0 { "untouched" } else { "completed" };
        assert_eq!(shape(&report), [done, "untouched", "untouched"], "{case}");
        assert_eq!(first.path.is_file(), case == 0);
        assert!(second.path.is_file() && third.path.is_file());
        assert_eq!(loose(&library).await, 0);
    }
}

#[tokio::test]
async fn bulk_execution_is_not_reauthorized_after_a_competing_cancellation() {
    let library = Library::new().await;
    let [first, second, third] = &three(&library).await;
    let (store, _entered, _resume) = PausedStore::new(&library, PauseAt::BeforeWriter);
    store.disarm();
    let fault = store.clone();
    let service = bulk_over(&library, store).await;
    let approval = approve(&library, &service, &[first, second, third]).await;
    let other = self::service(&library, library.store.clone()).await;
    let cancel = CancelContentRemovalReviewInput {
        selection: ContentRemovalReviewSelection {
            library: approval.library().clone(),
            key: ContentRemovalReviewKey {
                id: approval.items()[1].request().review_id,
                recording_id: second.id.clone(),
                scope: WholeRecording,
            },
        },
        expected_revision: 0,
        at_ms: NOW + 1,
    };
    *fault.fault.lock().unwrap() = Some(Fault::AfterSettle(Box::pin(async move {
        other.cancel(cancel).await.unwrap();
    })));
    let report = run(&service, approval, &BulkDeletionCancellation::default()).await;
    assert_eq!(shape(&report), ["completed", "failed", "untouched"]);
    assert_eq!(
        failure(&report, 1),
        &BulkDeletionFailure::Approval(CarryRefusal::ReceiptChanged)
    );
    assert!(second.path.is_file() && third.path.is_file());
}

#[tokio::test]
async fn interrupted_bulk_deletion_is_recovered_only_explicitly() {
    for case in 0..3 {
        let library = Library::new().await;
        let [first, second, third] = &three(&library).await;
        let (store, _entered, _resume) = PausedStore::new(&library, PauseAt::BeforeWriter);
        store.disarm();
        *store.fault.lock().unwrap() = Some(match case {
            0 => Fault::FailStart,
            1 => Fault::FailSettle,
            _ => Fault::LoseSettleCommit,
        });
        let service = bulk_over(&library, store).await;
        let approval = approve(&library, &service, &[first, second, third]).await;
        let report = run(&service, approval, &BulkDeletionCancellation::default()).await;
        assert!(second.path.is_file() && third.path.is_file());
        assert_eq!(first.path.is_file(), case == 0);
        assert_eq!(loose(&library).await, 0);
        assert!(!report.cancelled && report.unretired.is_empty());
        if case == 2 {
            // Read back as complete, but the error still stops the set.
            assert_eq!(shape(&report), ["completed", "untouched", "untouched"]);
            continue;
        }
        assert_eq!(shape(&report), ["recovery", "untouched", "untouched"]);
        let BulkDeletionOutcome::NeedsRecovery { selection, .. } = &report.items[0].outcome else {
            unreachable!()
        };

        // Reopen. Nothing resumes by itself, and a new review reports it.
        let reopened = Arc::new(SqliteStore::new(
            open_existing(&library.database).await.unwrap(),
        ));
        let removal = self::service(&library, reopened).await;
        let live = removal
            .live_content_deletion(&first.id, &selection.review.library, WholeRecording)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(live.operation_id, selection.operation_id);
        assert_eq!(live.review_id, selection.review.key.id);
        assert_eq!(live.started_at_ms.is_some(), case == 1);
        if case == 0 {
            removal
                .cancel_transcript_deletion(selection.clone(), NOW + 3)
                .await
                .unwrap();
            assert!(first.path.is_file());
        } else {
            assert!(matches!(
                removal.delete_content(selection.clone(), NOW + 3).await,
                Ok(DeleteTranscriptOutcome::Deleted(_))
            ));
        }
        assert!(
            removal
                .live_content_deletion(&first.id, &selection.review.library, WholeRecording)
                .await
                .unwrap()
                .is_none()
        );
        assert!(second.path.is_file() && third.path.is_file());
    }
}

#[tokio::test]
async fn bulk_execution_refuses_a_confirmation_that_showed_other_record_details() {
    let library = Library::new().await;
    let [first, second, _] = &three(&library).await;
    let service = bulk(&library, |_, _| true).await;
    let tamper: [fn(&mut Recording); 7] = [
        |r| r.source_title.push('x'),
        |r| r.title_override = Some("another title".into()),
        |r| r.generated_title = Some("another title".into()),
        |r| r.created_at.push('x'),
        |r| r.duration_ms = Some(r.duration_ms.unwrap_or(0) + 1),
        |r| r.source_key.push('x'),
        |r| r.source_kind.push('x'),
    ];
    for (case, tamper) in tamper.into_iter().enumerate() {
        let approval = approve(&library, &service, &[first, second]).await;
        let mut confirmation = confirm(&approval);
        tamper(&mut confirmation.shown[1].selected);
        let refusal = service
            .execute(
                approval,
                confirmation,
                NOW + 1,
                &BulkDeletionCancellation::default(),
            )
            .await
            .err();
        assert_eq!(refusal, Some(BulkExecutionRefusal::Mismatched), "{case}");
        let (_, _, intents, deletions) = counts(&library).await;
        assert_eq!((intents, deletions, loose(&library).await), (0, 0, 0));
        assert!(first.path.is_file() && second.path.is_file());
    }
}

#[tokio::test]
async fn bulk_execution_cancelled_during_the_up_front_check_reads_and_deletes_nothing_more() {
    let library = Library::new().await;
    let [first, second, third] = &three(&library).await;
    let cancel = Arc::new(BulkDeletionCancellation::default());
    let armed = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(Mutex::new(Vec::new()));
    let (flag, on, seen) = (cancel.clone(), armed.clone(), reads.clone());
    let service = bulk(&library, move |read, _| {
        if on.load(Ordering::SeqCst) {
            seen.lock().unwrap().push(read.to_string());
            flag.cancel();
        }
        true
    })
    .await;
    let approval = approve(&library, &service, &[first, second, third]).await;
    armed.store(true, Ordering::SeqCst);
    let report = run(&service, approval, &cancel).await;
    assert!(report.cancelled && report.unretired.is_empty());
    assert_eq!(shape(&report), ["untouched"; 3]);
    let reads = reads.lock().unwrap().clone();
    assert!(!reads.is_empty() && reads.iter().all(|read| read == &first.id));
    let (_, _, intents, deletions) = counts(&library).await;
    assert_eq!((intents, deletions, loose(&library).await), (0, 0, 0));
    assert!(first.path.is_file() && second.path.is_file() && third.path.is_file());
}
