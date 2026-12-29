use super::{
    locked_audio_review::{approval, review, service},
    *,
};
use parakeet_application::{LibraryQueries, storage::content::removal::*};
use parakeet_infrastructure::cleanup::StorageGate;
use std::{os::unix::fs::PermissionsExt, time::Duration};
use tokio::sync::oneshot;

pub(super) async fn intent(library: &Library, plan: &AudioRemovalPlan) -> HeldAudioRemovalIntent {
    let store = library.store.clone();
    service(library)
        .with_revalidated(approval(plan), move |checked| async move {
            checked.record_intent(&*store, NOW + 1).await.unwrap()
        })
        .await
        .unwrap()
}

async fn reopened(library: &Library, plan: &AudioRemovalPlan) -> AudioRemovalJournal {
    SqliteStore::new(open_read_only(&library.database).await.unwrap())
        .audio_removal_journal(&plan.evidence.id)
        .await
        .unwrap()
        .unwrap()
}

pub(super) fn private_dir(root: &Path, plan: &AudioRemovalPlan) -> PathBuf {
    let mut builder = fs::DirBuilder::new();
    use std::os::unix::fs::DirBuilderExt;
    builder.recursive(true).mode(0o700);
    let parent = root
        .join(".owned-audio-recovery")
        .join(&plan.evidence.id)
        .join("files");
    builder.create(&parent).unwrap();
    parent
}

#[tokio::test]
async fn real_ordered_staging_preserves_locators_and_verified_payloads_after_reopen() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    let before = serde_json::to_value(library.store.detail(&seed.id).await.unwrap()).unwrap();
    let bytes: Vec<_> = plan
        .evidence
        .tracks
        .iter()
        .map(|track| fs::read(&track.saved_path).unwrap())
        .collect();

    let staged = service(&library)
        .stage_approved(approval(&plan), NOW + 1)
        .await
        .unwrap();
    assert_eq!(staged.plan_id, plan.evidence.id);
    assert_eq!(staged.staged_tracks, 2);
    assert!(staged.stop.is_none());
    let receipt = reopened(&library, &plan).await;
    assert_eq!(receipt.evidence, plan.evidence);
    for ((entry, track), bytes) in receipt.entries.iter().zip(&plan.evidence.tracks).zip(bytes) {
        let destination = library.root.join(&entry.staging_relative_path);
        assert!(!Path::new(&track.saved_path).exists());
        assert_eq!(fs::read(&destination).unwrap(), bytes);
        let stat = fs::metadata(&destination).unwrap();
        assert_eq!(stat.ino(), track.identity.inode);
        assert_eq!(stat.dev(), track.identity.device);
        assert_eq!(stat.nlink(), 1);
        assert_eq!(
            LocalAudioIdentity
                .identify(&destination)
                .await
                .unwrap()
                .sha256,
            track.sha256
        );
        assert_eq!(entry.state, AudioRecoveryState::Staged);
        for parent in destination.ancestors().skip(1).take(3) {
            assert_eq!(
                fs::metadata(parent).unwrap().permissions().mode() & 0o7777,
                0o700
            );
        }
    }

    assert_eq!(
        serde_json::to_value(library.store.detail(&seed.id).await.unwrap()).unwrap(),
        before
    );
    assert!(matches!(
        service(&library)
            .stage_approved(approval(&plan), NOW + 2)
            .await,
        Err(StageOwnedAudioError::Revalidate(
            RevalidateAudioRemovalError::Reserved
        ))
    ));
}

#[tokio::test]
async fn interruption_before_and_after_moving_never_issues_an_unjournaled_rename() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let held = intent(&library, &plan).await;
    let destination = library
        .root
        .join(&held.receipt().entries[0].staging_relative_path);
    assert_eq!(
        reopened(&library, &plan).await.entries[0].state,
        AudioRecoveryState::Pending
    );
    assert!(seed.path.is_file());
    assert!(!destination.exists());

    sqlx::query(
        "CREATE TRIGGER fixture_refuse_moving BEFORE UPDATE ON owned_audio_recovery_entries
        WHEN NEW.state = 'moving' BEGIN SELECT RAISE(ABORT, 'fixture'); END",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    assert!(matches!(
        held.prepare_move(&*library.store, 0, NOW + 2).await,
        Err(AudioRemovalMoveError::Persistence(_))
    ));
    assert_eq!(
        reopened(&library, &plan).await.entries[0].state,
        AudioRecoveryState::Pending
    );
    assert!(seed.path.is_file());
    assert!(!destination.exists());
    sqlx::query("DROP TRIGGER fixture_refuse_moving")
        .execute(&library.pool)
        .await
        .unwrap();

    let ticket = held
        .prepare_move(&*library.store, 0, NOW + 3)
        .await
        .unwrap();
    // Lose the one-use ticket as if interrupted before entering the adapter.
    drop(ticket);
    assert_eq!(
        reopened(&library, &plan).await.entries[0].state,
        AudioRecoveryState::Moving
    );
    assert!(matches!(
        held.prepare_move(&*library.store, 0, NOW + 4).await,
        Err(AudioRemovalMoveError::OutOfOrder)
    ));
    assert!(seed.path.is_file());
    assert!(!destination.exists());
}

#[tokio::test]
async fn real_rename_before_settlement_is_recoverable_after_driver_failure() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let held = intent(&library, &plan).await;
    let ticket = held
        .prepare_move(&*library.store, 0, NOW + 2)
        .await
        .unwrap();
    let bytes = fs::read(&seed.path).unwrap();
    let (moved, arrived) = oneshot::channel();
    let (release, finish) = oneshot::channel();
    let store = library.store.clone();
    let caller = tokio::spawn(async move {
        ticket
            .with_move(store, NOW + 3, move |access| async move {
                moved.send(access.stage().await).unwrap();
                finish.await.unwrap();
                panic!("synthetic interruption before journal settlement")
            })
            .await
    });
    arrived.await.unwrap().unwrap();
    let receipt = reopened(&library, &plan).await;
    assert_eq!(receipt.entries[0].state, AudioRecoveryState::Moving);
    assert!(!seed.path.exists());
    let staged = library.root.join(&receipt.entries[0].staging_relative_path);
    assert_eq!(fs::read(&staged).unwrap(), bytes);
    release.send(()).unwrap();
    assert!(matches!(
        caller.await.unwrap(),
        Err(AudioRemovalMoveError::Inspection(_))
    ));
    drop(held);
    assert_eq!(reopened(&library, &plan).await, receipt);
    assert_eq!(fs::read(staged).unwrap(), bytes);
}

#[tokio::test]
async fn journal_failure_after_real_rename_leaves_moving_and_stops_later_tracks() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    let original = &plan.evidence.tracks[0].saved_path;
    let bytes = fs::read(original).unwrap();
    sqlx::query(
        "CREATE TRIGGER fixture_refuse_settlement BEFORE UPDATE ON owned_audio_recovery_entries
        WHEN NEW.state = 'staged' BEGIN SELECT RAISE(ABORT, 'fixture'); END",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    let result = service(&library)
        .stage_approved(approval(&plan), NOW + 1)
        .await
        .unwrap();
    assert_eq!(result.staged_tracks, 0);
    assert!(matches!(
        result.stop,
        Some(AudioStagingStop::Boundary(
            AudioRemovalMoveError::Persistence(_)
        ))
    ));
    let receipt = reopened(&library, &plan).await;
    assert_eq!(receipt.entries[0].state, AudioRecoveryState::Moving);
    assert_eq!(receipt.entries[1].state, AudioRecoveryState::Pending);
    assert!(!Path::new(original).exists());
    assert_eq!(
        fs::read(library.root.join(&receipt.entries[0].staging_relative_path)).unwrap(),
        bytes
    );
    assert!(Path::new(&plan.evidence.tracks[1].saved_path).is_file());
    assert!(
        !library
            .root
            .join(&receipt.entries[1].staging_relative_path)
            .exists()
    );
}

#[tokio::test]
async fn an_occupied_destination_stops_after_partial_staging_and_preserves_both_files() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    let destination = private_dir(&library.root, &plan).join("1");
    fs::write(&destination, b"synthetic conflicting payload").unwrap();
    let intact = &plan.evidence.tracks[1].saved_path;
    let bytes = fs::read(intact).unwrap();

    let result = service(&library)
        .stage_approved(approval(&plan), NOW + 1)
        .await
        .unwrap();
    assert_eq!(result.staged_tracks, 1);
    assert!(matches!(
        result.stop,
        Some(AudioStagingStop::Transfer(
            AudioStageFileError::DestinationOccupied
        ))
    ));
    let receipt = reopened(&library, &plan).await;
    assert_eq!(receipt.entries[0].state, AudioRecoveryState::Staged);
    assert_eq!(receipt.entries[1].state, AudioRecoveryState::NeedsAttention);
    assert_eq!(fs::read(intact).unwrap(), bytes);
    assert_eq!(
        fs::read(&destination).unwrap(),
        b"synthetic conflicting payload"
    );
    assert!(
        library
            .root
            .join(&receipt.entries[0].staging_relative_path)
            .is_file()
    );
}

#[tokio::test]
async fn symlink_and_nonprivate_recovery_paths_are_refused() {
    for linked in [true, false] {
        let library = Library::new().await;
        let seed = library.seed(A, None, &TEXT).await;
        let plan = review(&library, &seed).await;
        let recovery = library.root.join(".owned-audio-recovery");
        let outside = tempfile::tempdir().unwrap();
        if linked {
            symlink(outside.path(), &recovery).unwrap();
        } else {
            fs::create_dir(&recovery).unwrap();
            fs::set_permissions(&recovery, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let result = service(&library)
            .stage_approved(approval(&plan), NOW + 1)
            .await
            .unwrap();
        assert!(matches!(
            result.stop,
            Some(AudioStagingStop::Transfer(
                AudioStageFileError::UnsafeDestination
            ))
        ));
        assert_eq!(
            reopened(&library, &plan).await.entries[0].state,
            AudioRecoveryState::NeedsAttention
        );
        assert!(seed.path.is_file());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn native_adapter_refuses_replacement_and_new_links_after_ticket_checks() {
    for linked in [true, false] {
        let library = Library::new().await;
        let seed = library.seed(A, None, &TEXT).await;
        let plan = review(&library, &seed).await;
        let held = intent(&library, &plan).await;
        let ticket = held
            .prepare_move(&*library.store, 0, NOW + 2)
            .await
            .unwrap();
        let path = seed.path.clone();
        let original = fs::read(&path).unwrap();
        let bytes = original.clone();
        let state = ticket
            .with_move(library.store.clone(), NOW + 3, move |access| async move {
                let changed = path.with_extension("fixture-change");
                if linked {
                    fs::hard_link(&path, &changed).unwrap();
                } else {
                    let modified = fs::metadata(&path).unwrap().modified().unwrap();
                    fs::write(&changed, bytes).unwrap();
                    fs::File::open(&changed)
                        .unwrap()
                        .set_modified(modified)
                        .unwrap();
                    fs::rename(&changed, &path).unwrap();
                }
                assert!(matches!(
                    access.stage().await,
                    Err(AudioStageFileError::SourceChanged)
                ));
                AudioMoveResult::NeedsAttention
            })
            .await
            .unwrap();
        assert_eq!(state.state, AudioRecoveryState::NeedsAttention);
        assert!(!library.root.join(state.staging_relative_path).exists());
        assert_eq!(fs::read(seed.path).unwrap(), original);
    }
}

#[tokio::test]
async fn dropped_caller_keeps_guards_until_real_transfer_is_settled() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let held = intent(&library, &plan).await;
    let ticket = held
        .prepare_move(&*library.store, 0, NOW + 2)
        .await
        .unwrap();
    drop(held);
    let (moved, arrived) = oneshot::channel();
    let (release, finish) = oneshot::channel();
    let store = library.store.clone();
    let caller = tokio::spawn(async move {
        ticket
            .with_move(store, NOW + 3, move |access| async move {
                access.stage().await.unwrap();
                moved.send(()).unwrap();
                finish.await.unwrap();
                AudioMoveResult::Staged
            })
            .await
    });
    arrived.await.unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let gate = StorageGate::for_database(&library.database).unwrap();
    assert!(gate.acquire(true).await.is_err());
    assert_eq!(
        reopened(&library, &plan).await.entries[0].state,
        AudioRecoveryState::Moving
    );
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if reopened(&library, &plan).await.entries[0].state == AudioRecoveryState::Staged
                && gate.acquire(true).await.is_ok()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(!seed.path.exists());
}
