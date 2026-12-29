use super::{
    locked_audio_review::{approval, review, service},
    owned_audio_review::review_service,
    *,
};
use parakeet_application::{LibraryQueries, processing::RunWrites, storage::content::removal::*};
use parakeet_infrastructure::cleanup::StorageGate;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::time::Duration;
use tokio::sync::oneshot;

async fn intent(
    library: &Library,
    plan: &AudioRemovalPlan,
) -> Result<HeldAudioRemovalIntent, RecordAudioRemovalIntentError> {
    let store = library.store.clone();
    service(library)
        .with_revalidated(approval(plan), |checked| async move {
            checked.record_intent(&*store, NOW + 1).await
        })
        .await
        .unwrap()
}

async fn independent(library: &Library) -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&library.database)
                .busy_timeout(Duration::from_millis(65))
                .foreign_keys(true),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn cancelled_transaction_and_failed_entry_creation_leave_no_reservation() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let store = library.store.clone();
    service(&library)
        .with_revalidated(approval(&plan), |mut checked| async move {
            let plan = checked.plan().clone();
            let pending = store
                .reserve_audio_removal(checked.unit(), &plan, NOW + 1)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(pending.entries[0].state, AudioRecoveryState::Pending);
            // Leaving the callback without committing rolls back header and entries.
        })
        .await
        .unwrap();
    assert!(
        library
            .store
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .is_none()
    );

    sqlx::query(
        "CREATE TRIGGER fixture_reject_entry BEFORE INSERT ON owned_audio_recovery_entries
         BEGIN SELECT RAISE(ABORT, 'injected journal insertion failure'); END",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    assert!(matches!(
        intent(&library, &plan).await,
        Err(RecordAudioRemovalIntentError::Persistence(_))
    ));
    assert!(
        library
            .store
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        review_service(&library)
            .show(&plan.evidence.id)
            .await
            .unwrap()
            .state,
        AudioRemovalPlanState::Reviewed
    );
    assert!(seed.path.is_file());
    drop(
        StorageGate::for_database(&library.database)
            .unwrap()
            .acquire(true)
            .await
            .unwrap(),
    );
}

#[tokio::test]
async fn committed_receipt_reopens_and_protects_parent_rows_and_competing_plans() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let competing = review(&library, &seed).await;
    let before = serde_json::to_value(library.store.detail(&seed.id).await.unwrap()).unwrap();
    let journal = intent(&library, &plan).await.unwrap();
    let receipt = journal.receipt().clone();
    assert_eq!(receipt.evidence, plan.evidence);
    assert_eq!(receipt.reviewed_digest, plan.digest);
    assert_eq!(receipt.intended_at_ms, NOW + 1);
    assert_eq!(receipt.entries.len(), 1);
    assert_eq!(receipt.entries[0].track_id, seed.track);
    assert_eq!(receipt.entries[0].state, AudioRecoveryState::Pending);
    let stage = format!(".owned-audio-recovery/{}/files/0", plan.evidence.id);
    assert_eq!(receipt.entries[0].staging_relative_path, stage);
    assert!(!library.root.join(stage).exists());
    assert!(
        StorageGate::for_database(&library.database)
            .unwrap()
            .acquire(false)
            .await
            .is_err()
    );
    drop(journal);

    let reopened = SqliteStore::new(open_read_only(&library.database).await.unwrap());
    for _ in 0..2 {
        assert_eq!(
            reopened
                .audio_removal_journal(&plan.evidence.id)
                .await
                .unwrap()
                .unwrap(),
            receipt
        );
    }
    assert!(
        reopened
            .audio_removal_journal(&competing.evidence.id)
            .await
            .unwrap()
            .is_none()
    );
    let review = review_service(&library);
    for (plan, state) in [
        (&plan, AudioRemovalPlanState::Reserved),
        (&competing, AudioRemovalPlanState::CompetingIntent),
    ] {
        assert_eq!(review.show(&plan.evidence.id).await.unwrap().state, state);
        assert!(matches!(
            review.cancel(&plan.evidence.id, NOW + 3).await,
            Err(CancelAudioRemovalPlanError::Reserved)
        ));
        assert!(matches!(
            service(&library)
                .with_revalidated(approval(plan), |_| async { panic!("reserved recording") })
                .await,
            Err(RevalidateAudioRemovalError::Reserved)
        ));
    }
    assert!(matches!(
        review.review(&seed.id, NOW + 4).await,
        Err(ReviewOwnedAudioError::Reserved)
    ));
    // The constraints also protect journal history from other SQL clients.
    assert!(
        sqlx::query("UPDATE owned_audio_removal_plans SET cancelled_at_ms = 7 WHERE id = ?")
            .bind(&plan.evidence.id)
            .execute(&library.pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM recordings WHERE id = ?")
            .bind(&seed.id)
            .execute(&library.pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM owned_audio_removal_plans WHERE id = ?")
            .bind(&plan.evidence.id)
            .execute(&library.pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM owned_audio_removal_intents WHERE plan_id = ?")
            .bind(&plan.evidence.id)
            .execute(&library.pool)
            .await
            .is_err()
    );
    assert_eq!(
        reopened
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .unwrap(),
        receipt
    );
    assert_eq!(
        serde_json::to_value(library.store.detail(&seed.id).await.unwrap()).unwrap(),
        before
    );
    assert!(seed.path.is_file());
}

#[tokio::test]
async fn cancellation_and_competition_are_serialized_with_intent() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let competing = review(&library, &seed).await;
    let (locked, ready) = oneshot::channel();
    let (proceed, wait) = oneshot::channel();
    let launch = service(&library);
    let store = library.store.clone();
    let approved = approval(&plan);
    let writer = tokio::spawn(async move {
        launch
            .with_revalidated(approved, |checked| async move {
                locked.send(()).unwrap();
                wait.await.unwrap();
                checked.record_intent(&*store, NOW + 1).await.unwrap()
            })
            .await
            .unwrap()
    });
    ready.await.unwrap();

    let canceller = SqliteStore::new(independent(&library).await);
    // SQLite refuses a writer while the reservation continuation owns the
    // checked transaction. A repeated cancellation will see Reserved.
    assert!(
        canceller
            .cancel_audio_removal_plan(&plan.evidence.id, NOW + 2)
            .await
            .is_err()
    );
    assert!(matches!(
        service(&library)
            .with_revalidated(approval(&competing), |_| async {
                panic!("competing reservation")
            })
            .await,
        Err(RevalidateAudioRemovalError::Acquire(
            AcquireAudioRemovalLocksError::Busy(AudioRemovalLeaseKind::Storage)
        ))
    ));
    proceed.send(()).unwrap();
    let committed = writer.await.unwrap();
    assert_eq!(
        canceller
            .cancel_audio_removal_plan(&plan.evidence.id, NOW + 3)
            .await
            .unwrap()
            .unwrap()
            .state,
        AudioRemovalPlanState::Reserved
    );
    drop(committed);

    let other = Library::new().await;
    let seed = other.seed(A, None, &TEXT).await;
    let cancelled = review(&other, &seed).await;
    review_service(&other)
        .cancel(&cancelled.evidence.id, NOW)
        .await
        .unwrap();
    assert!(matches!(
        service(&other)
            .with_revalidated(approval(&cancelled), |_| async {
                panic!("cancelled intent")
            })
            .await,
        Err(RevalidateAudioRemovalError::Cancelled)
    ));
    assert!(
        other
            .store
            .audio_removal_journal(&cancelled.evidence.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn moving_is_durable_and_a_writer_cannot_interleave_with_transfer() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let journal = intent(&library, &plan).await.unwrap();
    let prepared = journal
        .prepare_move(&*library.store, 0, NOW + 2)
        .await
        .unwrap();
    let reopened = SqliteStore::new(open_read_only(&library.database).await.unwrap());
    assert_eq!(
        reopened
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .unwrap()
            .entries[0]
            .state,
        AudioRecoveryState::Moving
    );
    assert!(matches!(
        journal.prepare_move(&*library.store, 0, NOW + 3).await,
        Err(AudioRemovalMoveError::OutOfOrder)
    ));

    let (entered, ready) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    let (completed, done) = oneshot::channel();
    let store = library.store.clone();
    let path = seed.path.clone();
    let task = tokio::spawn(async move {
        let state = prepared
            .with_move(store.clone(), NOW + 4, |access| async move {
                assert_eq!(access.track().saved_path, path.to_str().unwrap());
                assert!(path.is_file());
                assert_eq!(access.entry().state, AudioRecoveryState::Moving);
                entered.send(()).unwrap();
                wait.await.unwrap();
                // Simulate the adapter receipt. The fixture never moves a file.
                AudioMoveResult::Staged
            })
            .await;
        completed.send(state).unwrap();
    });
    ready.await.unwrap();
    let other = independent(&library).await;
    let write =
        sqlx::query("UPDATE content_retention_policy SET revision = revision + 1 WHERE id = 1")
            .execute(&other)
            .await
            .unwrap_err();
    let sqlx::Error::Database(error) = write else {
        panic!("{write}")
    };
    assert_eq!(error.code().as_deref(), Some("5"));
    assert!(
        StorageGate::for_database(&library.database)
            .unwrap()
            .acquire(true)
            .await
            .is_err()
    );
    release.send(()).unwrap();
    assert_eq!(
        done.await.unwrap().unwrap().state,
        AudioRecoveryState::Staged
    );
    task.await.unwrap();
    assert_eq!(
        reopened
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .unwrap()
            .entries[0]
            .state,
        AudioRecoveryState::Staged
    );
    assert!(matches!(
        journal.prepare_move(&*library.store, 0, NOW + 5).await,
        Err(AudioRemovalMoveError::OutOfOrder)
    ));
    drop(journal);
    drop(
        StorageGate::for_database(&library.database)
            .unwrap()
            .acquire(true)
            .await
            .unwrap(),
    );
    assert!(seed.path.is_file());
}

#[tokio::test]
async fn newer_dependencies_and_runs_stop_the_per_move_callback() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let journal = intent(&library, &plan).await.unwrap();
    let ticket = journal
        .prepare_move(&*library.store, 0, NOW + 2)
        .await
        .unwrap();

    library
        .store
        .start(&ProcessingRun {
            id: uuid::Uuid::new_v4().to_string(),
            recording_id: seed.id.clone(),
            kind: "transcription".into(),
            model: "fixture".into(),
            model_revision: "1".into(),
            started_at: THEN.into(),
            completed_at: None,
            status: "running".into(),
            result: json!({}),
            configuration: json!({}),
            error: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        ticket
            .with_move(library.store.clone(), NOW + 3, |_| async {
                panic!("new live run")
            })
            .await,
        Err(AudioRemovalMoveError::ActiveProcessing)
    ));
    assert!(matches!(
        journal.prepare_move(&*library.store, 0, NOW + 4).await,
        Err(AudioRemovalMoveError::ActiveProcessing)
    ));
    assert_eq!(
        library
            .store
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .unwrap()
            .entries[0]
            .state,
        AudioRecoveryState::Moving
    );

    let other = Library::new().await;
    let seed = other.seed(A, None, &TEXT).await;
    let plan = review(&other, &seed).await;
    let journal = intent(&other, &plan).await.unwrap();
    let ticket = journal
        .prepare_move(&*other.store, 0, NOW + 2)
        .await
        .unwrap();
    other.profile().await;
    other.enroll(&seed).await;
    assert!(matches!(
        ticket
            .with_move(other.store.clone(), NOW + 3, |_| async {
                panic!("new enrollment")
            })
            .await,
        Err(AudioRemovalMoveError::StaleRevision { .. })
    ));
    assert!(seed.path.is_file());
}

#[tokio::test]
async fn failure_or_interruption_leaves_a_recoverable_journal() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let journal = intent(&library, &plan).await.unwrap();

    sqlx::query(
        "CREATE TRIGGER fixture_no_prepare BEFORE UPDATE ON owned_audio_recovery_entries
        WHEN NEW.state = 'moving' BEGIN SELECT RAISE(ABORT, 'injected prepare failure'); END",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    assert!(matches!(
        journal.prepare_move(&*library.store, 0, NOW + 2).await,
        Err(AudioRemovalMoveError::Persistence(_))
    ));
    assert_eq!(
        library
            .store
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .unwrap()
            .entries[0]
            .state,
        AudioRecoveryState::Pending
    );
    sqlx::query("DROP TRIGGER fixture_no_prepare")
        .execute(&library.pool)
        .await
        .unwrap();

    let ticket = journal
        .prepare_move(&*library.store, 0, NOW + 3)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER fixture_no_settlement BEFORE UPDATE ON owned_audio_recovery_entries
        WHEN NEW.state = 'staged' BEGIN SELECT RAISE(ABORT, 'injected settlement failure'); END",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    assert!(matches!(
        ticket
            .with_move(library.store.clone(), NOW + 4, |_| async {
                AudioMoveResult::Staged
            })
            .await,
        Err(AudioRemovalMoveError::Persistence(_))
    ));
    drop(journal);
    let reopened = SqliteStore::new(open_read_only(&library.database).await.unwrap());
    assert_eq!(
        reopened
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .unwrap()
            .entries[0]
            .state,
        AudioRecoveryState::Moving
    );
    assert!(seed.path.is_file());
}

#[tokio::test]
async fn journal_keeps_exact_multi_track_order_and_holds_after_attention() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    assert_eq!(plan.evidence.tracks.len(), 2);
    let journal = intent(&library, &plan).await.unwrap();
    for (index, (track, row)) in plan
        .evidence
        .tracks
        .iter()
        .zip(&journal.receipt().entries)
        .enumerate()
    {
        assert_eq!(row.ordinal, index as u32);
        assert_eq!(row.track_id, track.track_id);
        assert_eq!(
            row.staging_relative_path,
            format!(".owned-audio-recovery/{}/files/{index}", plan.evidence.id)
        );
        assert_eq!(row.state, AudioRecoveryState::Pending);
        assert!(Path::new(&track.saved_path).is_file());
    }
    assert!(matches!(
        journal.prepare_move(&*library.store, 1, NOW + 2).await,
        Err(AudioRemovalMoveError::OutOfOrder)
    ));
    let first = journal
        .prepare_move(&*library.store, 0, NOW + 2)
        .await
        .unwrap();

    let (entered, ready) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    let store = library.store.clone();
    let caller = tokio::spawn(async move {
        first
            .with_move(store, NOW + 3, |access| async move {
                assert_eq!(access.entry().ordinal, 0);
                entered.send(()).unwrap();
                wait.await.unwrap();
                AudioMoveResult::Staged
            })
            .await
    });
    ready.await.unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    assert!(
        StorageGate::for_database(&library.database)
            .unwrap()
            .acquire(true)
            .await
            .is_err()
    );
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let receipt = library
                .store
                .audio_removal_journal(&plan.evidence.id)
                .await
                .unwrap()
                .unwrap();
            if receipt.entries[0].state == AudioRecoveryState::Staged {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let second = journal
        .prepare_move(&*library.store, 1, NOW + 4)
        .await
        .unwrap();
    let other_track = plan.evidence.tracks[1].clone();
    let failed = second
        .with_move(library.store.clone(), NOW + 5, |access| async move {
            assert_eq!(access.track(), &other_track);
            AudioMoveResult::NeedsAttention
        })
        .await
        .unwrap();
    assert_eq!(failed.state, AudioRecoveryState::NeedsAttention);
    let receipt = library
        .store
        .audio_removal_journal(&plan.evidence.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        receipt
            .entries
            .iter()
            .map(|entry| entry.state)
            .collect::<Vec<_>>(),
        [
            AudioRecoveryState::Staged,
            AudioRecoveryState::NeedsAttention
        ]
    );
    assert!(matches!(
        journal.prepare_move(&*library.store, 1, NOW + 6).await,
        Err(AudioRemovalMoveError::OutOfOrder)
    ));
}

#[tokio::test]
async fn moved_or_replaced_source_is_rejected_at_each_writer_handoff() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let store = library.store.clone();
    let path = seed.path.clone();
    let cancelled = service(&library)
        .with_revalidated(approval(&plan), |checked| async move {
            let original = fs::read(&path).unwrap();
            let replacement = path.with_extension("fixture-first-replacement");
            fs::write(&replacement, original).unwrap();
            fs::rename(&replacement, &path).unwrap();
            checked.record_intent(&*store, NOW + 1).await
        })
        .await
        .unwrap();
    assert!(matches!(
        cancelled,
        Err(RecordAudioRemovalIntentError::ChangedTarget)
    ));
    assert!(
        library
            .store
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .is_none()
    );

    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let journal = intent(&library, &plan).await.unwrap();
    let ticket = journal
        .prepare_move(&*library.store, 0, NOW + 2)
        .await
        .unwrap();
    let replacement = seed.path.with_extension("fixture-second-replacement");
    fs::write(&replacement, fs::read(&seed.path).unwrap()).unwrap();
    fs::rename(&replacement, &seed.path).unwrap();
    assert!(matches!(
        ticket
            .with_move(library.store.clone(), NOW + 3, |_| async {
                panic!("replaced source")
            })
            .await,
        Err(AudioRemovalMoveError::ChangedTarget)
    ));
    assert_eq!(
        library
            .store
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .unwrap()
            .entries[0]
            .state,
        AudioRecoveryState::Moving
    );
    assert!(seed.path.is_file());
}
