use super::{
    locked_audio_review::{approval, pause_recovery, review, service, wait_entered},
    owned_audio_staging::{intent, private_dir},
    *,
};
use parakeet_application::{LibraryQueries, processing::RunWrites, storage::content::removal::*};
use parakeet_infrastructure::{cleanup::StorageGate, storage::LocalAudioRemovalLocking};
use std::time::Duration;

async fn reopened(library: &Library) -> AudioRecoveryService {
    let sqlite = open_read_only(&library.database).await.unwrap();
    AudioRecoveryService::new(
        Arc::new(SqliteStore::new(sqlite)),
        Arc::new(LocalAudioRemovalLocking::new(
            library.root.clone(),
            library.database.clone(),
        )),
    )
}

#[tokio::test]
async fn discovery_is_indexed_bounded_and_keeps_all_staged_intents_outstanding() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let staged = review(&library, &seed).await;
    assert_eq!(
        service(&library)
            .stage_approved(approval(&staged), NOW)
            .await
            .unwrap()
            .staged_tracks,
        1
    );
    let seed = library.seed(B, None, &TEXT).await;
    let second = review(&library, &seed).await;
    drop(intent(&library, &second).await);
    let seed = library
        .seed("8f174101-6819-4a71-848f-b763460461d0", None, &TEXT)
        .await;
    let unreserved = review(&library, &seed).await;

    let recovery = reopened(&library).await;
    let first = recovery.discover(None, 1).await.unwrap();
    let next_id = first.next_after_plan_id.as_deref().unwrap();
    assert_eq!(first.intents[0].plan_id, next_id);
    let last = recovery.discover(Some(next_id), 1).await.unwrap();
    assert!(last.next_after_plan_id.is_none());
    assert!(first.intents[0].plan_id < last.intents[0].plan_id);
    let mut expected = vec![staged.evidence.id.clone(), second.evidence.id.clone()];
    expected.sort_unstable();
    assert_eq!(
        expected,
        [
            first.intents[0].plan_id.clone(),
            last.intents[0].plan_id.clone()
        ]
    );
    assert!(
        recovery
            .discover(Some(&last.intents[0].plan_id), 1)
            .await
            .unwrap()
            .intents
            .is_empty()
    );
    assert!(matches!(
        recovery.journal(&unreserved.evidence.id).await,
        Err(InspectAudioRecoveryError::NotFound)
    ));
    assert!(matches!(
        recovery.discover(None, MAX_AUDIO_RECOVERY_PAGE + 1).await,
        Err(DiscoverAudioRecoveryError::Invalid(_))
    ));

    let stmt = format!(
        "EXPLAIN QUERY PLAN {}",
        include_str!("../../src/storage/discover_owned_audio_recovery.sql")
    );
    let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(&stmt)
        .bind(next_id)
        .bind(next_id)
        .bind(2_i64)
        .fetch_all(&library.pool)
        .await
        .unwrap();
    assert!(
        plan.iter().any(|row| row.3.contains(
            "SEARCH owned_audio_removal_intents USING INDEX owned_audio_removal_live_plan"
        )),
        "{plan:?}"
    );
}

#[tokio::test]
async fn reopened_pending_and_pre_rename_moving_are_original_only_without_creating_paths() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    let holder = intent(&library, &plan).await;
    drop(
        holder
            .prepare_move(&*library.store, 0, NOW + 2)
            .await
            .unwrap(),
    );
    drop(holder);
    for _ in 0..2 {
        let recovered = reopened(&library)
            .await
            .inspect(&plan.evidence.id)
            .await
            .unwrap();
        assert_eq!(
            recovered.journal.entries[0].state,
            AudioRecoveryState::Moving
        );
        assert_eq!(
            recovered.journal.entries[1].state,
            AudioRecoveryState::Pending
        );
        assert!(
            recovered
                .tracks
                .iter()
                .all(|track| track.location() == AudioRecoveryLocation::OriginalOnly)
        );
        assert!(!recovered.dependencies.locators_changed);
        assert!(
            recovered
                .dependencies
                .references
                .shared_track_ids
                .is_empty()
        );
        assert!(!recovered.dependencies.references.incomplete);
        assert!(!library.root.join(".owned-audio-recovery").exists());
    }
    assert!(seed.path.is_file());
}

#[tokio::test]
async fn real_post_rename_interruption_reopens_as_staging_only_without_replaying() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    let original_detail =
        serde_json::to_value(library.store.detail(&seed.id).await.unwrap()).unwrap();
    let holder = intent(&library, &plan).await;
    let ticket = holder
        .prepare_move(&*library.store, 0, NOW + 2)
        .await
        .unwrap();
    drop(holder);
    // A fault after native movement and before the journal update.
    assert!(matches!(
        ticket
            .with_move(library.store.clone(), NOW + 3, |access| async move {
                access.stage().await.unwrap();
                panic!("synthetic interruption after native move")
            })
            .await,
        Err(AudioRemovalMoveError::Inspection(_))
    ));
    let first = reopened(&library)
        .await
        .inspect(&plan.evidence.id)
        .await
        .unwrap();
    let again = reopened(&library)
        .await
        .inspect(&plan.evidence.id)
        .await
        .unwrap();
    assert_eq!(first, again);
    assert_eq!(first.journal.entries[0].state, AudioRecoveryState::Moving);
    assert_eq!(first.journal.entries[1].state, AudioRecoveryState::Pending);
    assert_eq!(
        first.tracks[0].location(),
        AudioRecoveryLocation::StagingOnly
    );
    assert_eq!(
        first.tracks[1].location(),
        AudioRecoveryLocation::OriginalOnly
    );
    assert_eq!(
        serde_json::to_value(library.store.detail(&seed.id).await.unwrap()).unwrap(),
        original_detail
    );
    assert!(matches!(
        service(&library)
            .stage_approved(approval(&plan), NOW + 4)
            .await,
        Err(StageOwnedAudioError::Revalidate(
            RevalidateAudioRemovalError::Reserved
        ))
    ));
}

#[tokio::test]
async fn partial_stage_preserves_two_occupied_names_and_guarded_classification() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    let occupied = private_dir(&library.root, &plan).join("1");
    fs::write(&occupied, b"unrelated bytes to preserve").unwrap();
    assert_eq!(
        service(&library)
            .stage_approved(approval(&plan), NOW + 1)
            .await
            .unwrap()
            .staged_tracks,
        1
    );
    let recovery = reopened(&library).await;
    let gate = StorageGate::for_database(&library.database).unwrap();
    recovery
        .with_inspection(&plan.evidence.id, move |inspection| async move {
            let report = inspection.report();
            assert_eq!(report.journal.entries[0].state, AudioRecoveryState::Staged);
            assert_eq!(
                report.journal.entries[1].state,
                AudioRecoveryState::NeedsAttention
            );
            assert_eq!(
                report.tracks[0].location(),
                AudioRecoveryLocation::StagingOnly
            );
            assert_eq!(report.tracks[1].location(), AudioRecoveryLocation::Conflict);
            assert!(matches!(
                report.tracks[1].staging,
                AudioRecoveryName::Occupied {
                    issue: AudioRecoveryPayloadIssue::WrongIdentity
                }
            ));
            assert!(gate.acquire(false).await.is_err());
        })
        .await
        .unwrap();
    assert_eq!(fs::read(occupied).unwrap(), b"unrelated bytes to preserve");
    assert!(Path::new(&plan.evidence.tracks[1].saved_path).is_file());
}

#[tokio::test]
async fn missing_hash_mismatch_symlink_and_hardlink_remain_distinct() {
    use AudioRecoveryPayloadIssue::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    drop(intent(&library, &plan).await);
    let recovery = reopened(&library).await;
    let modified = fs::metadata(&seed.path).unwrap().modified().unwrap();
    let mut content = fs::read(&seed.path).unwrap();
    content[0] ^= 1;
    // Same inode, reviewed mtime and size. Only the streamed digest rejects it.
    fs::write(&seed.path, &content).unwrap();
    fs::File::open(&seed.path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let changed = recovery.inspect(&plan.evidence.id).await.unwrap();
    assert_eq!(
        changed.tracks[0].location(),
        AudioRecoveryLocation::Uncertain
    );
    assert_eq!(
        changed.tracks[0].original,
        AudioRecoveryName::Occupied {
            issue: DigestMismatch
        }
    );

    let staged_path = private_dir(&library.root, &plan).join("0");
    fs::hard_link(&seed.path, &staged_path).unwrap();
    let linked = recovery.inspect(&plan.evidence.id).await.unwrap();
    assert_eq!(linked.tracks[0].location(), AudioRecoveryLocation::Conflict);
    for name in [&linked.tracks[0].original, &linked.tracks[0].staging] {
        assert_eq!(
            name,
            &AudioRecoveryName::Occupied {
                issue: MultipleLinks
            }
        );
    }
    fs::remove_file(&staged_path).unwrap();
    symlink(&seed.path, &staged_path).unwrap();
    let symlinked = recovery.inspect(&plan.evidence.id).await.unwrap();
    assert_eq!(
        symlinked.tracks[0].location(),
        AudioRecoveryLocation::Conflict
    );
    assert_eq!(
        symlinked.tracks[0].staging,
        AudioRecoveryName::Occupied {
            issue: SymbolicLink
        }
    );
    fs::remove_file(&staged_path).unwrap();
    fs::remove_file(&seed.path).unwrap();
    fs::remove_dir(seed.path.parent().unwrap()).unwrap();
    let missing = recovery.inspect(&plan.evidence.id).await.unwrap();
    assert_eq!(missing.tracks[0].location(), AudioRecoveryLocation::Missing);
    assert!(!seed.path.parent().unwrap().exists());
    assert!(!staged_path.exists());
    let staging_directory = staged_path.parent().unwrap();
    fs::remove_dir(staging_directory).unwrap();
    symlink(library.root.join("absent-directory"), staging_directory).unwrap();
    let unsafe_parent = recovery.inspect(&plan.evidence.id).await.unwrap();
    assert_eq!(
        unsafe_parent.tracks[0].location(),
        AudioRecoveryLocation::Uncertain
    );
    assert_eq!(
        unsafe_parent.tracks[0].staging,
        AudioRecoveryName::Uncertain { issue: UnsafePath }
    );
}

#[tokio::test]
async fn unrelated_revisions_do_not_hide_staged_payloads_and_target_changes_are_reported() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    assert_eq!(
        service(&library)
            .stage_approved(approval(&plan), NOW + 1)
            .await
            .unwrap()
            .staged_tracks,
        1
    );
    let other = library.seed(B, None, &TEXT).await;
    let recovery = reopened(&library).await;
    let initial = recovery.inspect(&plan.evidence.id).await.unwrap();
    assert_ne!(
        initial.dependencies.reviewed_revision,
        initial.dependencies.observed_revision
    );
    assert_eq!(
        initial.tracks[0].location(),
        AudioRecoveryLocation::StagingOnly
    );
    assert!(!initial.dependencies.work_changed);
    assert!(!initial.dependencies.locators_changed);
    assert!(initial.dependencies.blockers.is_empty());

    let destination = library
        .root
        .join(&initial.journal.entries[0].staging_relative_path);
    // Repoint an off-recording saved locator through a symlink to the staged inode.
    fs::remove_file(&other.path).unwrap();
    symlink(&destination, &other.path).unwrap();
    library.profile().await;
    library.enroll(&seed).await;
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
            configuration: json!({"ownership_protocol":OWNERSHIP_PROTOCOL}),
            error: None,
        })
        .await
        .unwrap();
    let changed = recovery.inspect(&plan.evidence.id).await.unwrap();
    assert_eq!(
        changed.tracks[0].location(),
        AudioRecoveryLocation::StagingOnly
    );
    assert!(changed.dependencies.processing_scope_changed);
    assert!(changed.dependencies.work_changed);
    assert!(
        changed
            .dependencies
            .blockers
            .contains(&ContentPreviewBlocker::ConfirmedEnrollment)
    );
    assert!(
        changed
            .dependencies
            .blockers
            .contains(&ContentPreviewBlocker::ActiveProcessing)
    );
    assert_eq!(
        changed.dependencies.references.shared_track_ids,
        [seed.track.clone()].into()
    );
    assert!(!changed.dependencies.locators_changed);

    sqlx::query("UPDATE tracks SET data = json_set(data, '$.path', ?1) WHERE id = ?2")
        .bind(other.path.to_str().unwrap())
        .bind(&seed.track)
        .execute(&library.pool)
        .await
        .unwrap();
    let relinked = recovery.inspect(&plan.evidence.id).await.unwrap();
    assert!(relinked.dependencies.locators_changed);
    assert_eq!(
        relinked.tracks[0].location(),
        AudioRecoveryLocation::StagingOnly
    );
}

#[tokio::test]
async fn busy_and_wrong_scope_do_not_hide_journals_or_create_payload_directories() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let held = intent(&library, &plan).await;
    let recovery = reopened(&library).await;
    assert_eq!(recovery.discover(None, 1).await.unwrap().intents.len(), 1);
    assert_eq!(
        recovery.journal(&plan.evidence.id).await.unwrap(),
        *held.receipt()
    );
    assert!(matches!(
        recovery.inspect(&plan.evidence.id).await,
        Err(InspectAudioRecoveryError::Acquire(
            AcquireAudioRemovalLocksError::Busy(AudioRemovalLeaseKind::Storage)
        ))
    ));
    drop(held);

    let other = tempfile::tempdir().unwrap();
    let wrong = AudioRecoveryService::new(
        library.store.clone(),
        Arc::new(LocalAudioRemovalLocking::new(
            other.path().into(),
            library.database.clone(),
        )),
    );
    assert!(matches!(
        wrong.inspect(&plan.evidence.id).await,
        Err(InspectAudioRecoveryError::Acquire(
            AcquireAudioRemovalLocksError::ScopeChanged
        ))
    ));
    assert_eq!(fs::read_dir(other.path()).unwrap().count(), 0);
    assert!(!library.root.join(".owned-audio-recovery").exists());
}

#[tokio::test]
async fn evidence_churn_during_payload_inspection_retries_without_a_writer() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    drop(intent(&library, &plan).await);
    let (recovery, entered, resume) = pause_recovery(&library);
    let id = plan.evidence.id.clone();
    let worker = tokio::spawn(async move { recovery.inspect(&id).await });
    wait_entered(&entered).await;

    let policy = ContentRetentionService::new(library.store.clone(), library.store.clone());
    let revision = tokio::time::timeout(
        Duration::from_secs(2),
        policy.save_policy(SaveContentRetentionPolicyInput {
            expected_revision: plan.evidence.revision.policy,
            policy: ContentRetentionPolicy::default(),
        }),
    )
    .await
    .expect("recovery held a writer during payload inspection")
    .unwrap()
    .revision;
    let gate = StorageGate::for_database(&library.database).unwrap();
    assert!(gate.acquire(false).await.is_err());
    resume.send(()).unwrap();
    assert!(matches!(
        worker.await.unwrap(),
        Err(InspectAudioRecoveryError::ChangedDuringInspection { .. })
    ));

    let fresh = reopened(&library)
        .await
        .inspect(&plan.evidence.id)
        .await
        .unwrap();
    assert_eq!(fresh.dependencies.observed_revision.policy, revision);
    assert_eq!(
        fresh.tracks[0].location(),
        AudioRecoveryLocation::OriginalOnly
    );
    assert!(!fresh.dependencies.locators_changed);
    assert_eq!(fresh.journal.entries[0].state, AudioRecoveryState::Pending);
}

#[tokio::test]
async fn invalid_journal_sequence_is_discoverable_but_never_gets_guards() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    drop(intent(&library, &plan).await);
    // The approved digest remains valid, but this sequence could not have
    // been produced by the ordered staging driver.
    sqlx::query("UPDATE owned_audio_recovery_entries SET state = 'staged' WHERE plan_id = ? AND ordinal = 1")
        .bind(&plan.evidence.id).execute(&library.pool).await.unwrap();
    let recovery = reopened(&library).await;
    assert_eq!(
        recovery.discover(None, 1).await.unwrap().intents[0].plan_id,
        plan.evidence.id
    );
    assert!(matches!(
        recovery.inspect(&plan.evidence.id).await,
        Err(InspectAudioRecoveryError::JournalConflict)
    ));
    assert!(!library.root.join(".owned-audio-recovery").exists());
}

async fn restoration(library: &Library) -> AudioRestorationService<SqliteStore> {
    AudioRestorationService::new(
        Arc::new(SqliteStore::new(
            parakeet_database::open_existing(&library.database)
                .await
                .unwrap(),
        )),
        Arc::new(LocalAudioRemovalLocking::new(
            library.root.clone(),
            library.database.clone(),
        )),
    )
}

#[tokio::test]
async fn restore_retires_exact_approval_and_allows_fresh_review_after_reopen() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let competing = review(&library, &seed).await;
    let plan = review(&library, &seed).await;
    let before = serde_json::to_value(library.store.detail(&seed.id).await.unwrap()).unwrap();
    service(&library)
        .stage_approved(approval(&plan), NOW)
        .await
        .unwrap();
    // Unrelated evidence churn is allowed after acquiring a new inspection.
    library.seed(B, None, &TEXT).await;
    let receipt = restoration(&library)
        .await
        .restore(approval(&plan), NOW + 1)
        .await
        .unwrap();
    assert_eq!(receipt.restored_at_ms, NOW + 1);
    assert_eq!(
        reopened(&library)
            .await
            .journal(&plan.evidence.id)
            .await
            .unwrap()
            .restored_at_ms,
        Some(NOW + 1)
    );
    assert!(
        reopened(&library)
            .await
            .discover(None, 10)
            .await
            .unwrap()
            .intents
            .is_empty()
    );
    for (ordinal, track) in plan.evidence.tracks.iter().enumerate() {
        assert_eq!(
            fs::metadata(&track.saved_path).unwrap().ino(),
            track.identity.inode
        );
        assert!(
            !library
                .root
                .join(AudioRemovalJournal::staging_path(
                    &plan.evidence.id,
                    ordinal as u32
                ))
                .exists()
        );
    }
    assert_eq!(
        serde_json::to_value(library.store.detail(&seed.id).await.unwrap()).unwrap(),
        before
    );
    assert!(
        service(&library)
            .stage_approved(approval(&plan), NOW + 2)
            .await
            .is_err()
    );
    assert!(
        service(&library)
            .stage_approved(approval(&competing), NOW + 2)
            .await
            .is_err()
    );

    let fresh = review(&library, &seed).await;
    assert_ne!(fresh.evidence.id, plan.evidence.id);
    drop(intent(&library, &fresh).await);
    assert_eq!(
        restoration(&library)
            .await
            .restore(approval(&plan), NOW + 3)
            .await
            .unwrap(),
        receipt
    );
    let mut wrong = approval(&plan);
    wrong.reviewed_digest = fresh.digest;
    assert!(matches!(
        restoration(&library).await.restore(wrong, NOW + 3).await,
        Err(RecoverOwnedAudioError::JournalConflict)
    ));
}

#[tokio::test]
async fn restore_reopens_after_partial_move_and_preserves_occupied_original() {
    use super::locked_audio_review::{PausePoint, pause_adapter};
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    service(&library)
        .stage_approved(approval(&plan), NOW)
        .await
        .unwrap();
    let (adapter, entered, resume) = pause_adapter(&library, PausePoint::RestoreSecond);
    let worker = AudioRestorationService::new(library.store.clone(), adapter);
    let approved = approval(&plan);
    let task = tokio::spawn(async move { worker.restore(approved, NOW + 1).await });
    wait_entered(&entered).await;

    let second = &plan.evidence.tracks[1].saved_path;
    fs::write(second, b"unrelated occupied original").unwrap();
    assert!(Path::new(&plan.evidence.tracks[0].saved_path).is_file());
    assert!(matches!(
        restoration(&library)
            .await
            .restore(approval(&plan), NOW + 2)
            .await,
        Err(RecoverOwnedAudioError::Inspection(
            InspectAudioRecoveryError::Acquire(AcquireAudioRemovalLocksError::Busy(_))
        ))
    ));
    resume.send(()).unwrap();
    assert!(matches!(
        task.await.unwrap(),
        Err(RecoverOwnedAudioError::Files(_))
    ));

    let observed = reopened(&library)
        .await
        .inspect(&plan.evidence.id)
        .await
        .unwrap();
    assert_eq!(observed.journal.restoring_at_ms, Some(NOW + 1));
    assert_eq!(
        observed.tracks[0].location(),
        AudioRecoveryLocation::OriginalOnly
    );
    assert_eq!(
        observed.tracks[1].location(),
        AudioRecoveryLocation::Conflict
    );
    assert!(matches!(
        restoration(&library)
            .await
            .restore(approval(&plan), NOW + 3)
            .await,
        Err(RecoverOwnedAudioError::UnsafeTrack { ordinal: 1, .. })
    ));
    assert_eq!(fs::read(second).unwrap(), b"unrelated occupied original");
    fs::remove_file(second).unwrap(); // Only the disposable conflicting fixture.
    restoration(&library)
        .await
        .restore(approval(&plan), NOW + 4)
        .await
        .unwrap();
    assert_eq!(
        fs::metadata(second).unwrap().ino(),
        plan.evidence.tracks[1].identity.inode
    );
}

#[tokio::test]
async fn journal_faults_before_and_after_native_restore_remain_retryable() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    service(&library)
        .stage_approved(approval(&plan), NOW)
        .await
        .unwrap();
    for (column, moved) in [("restoring_at_ms", false), ("restored_at_ms", true)] {
        sqlx::raw_sql(&format!(
            "CREATE TRIGGER fixture_failure_{column} BEFORE UPDATE OF {column}
                ON owned_audio_removal_intents BEGIN SELECT RAISE(ABORT, 'fixture interruption'); END;"
        )).execute(&library.pool).await.unwrap();
        assert!(matches!(
            restoration(&library)
                .await
                .restore(approval(&plan), NOW + 1)
                .await,
            Err(RecoverOwnedAudioError::Persistence(_))
        ));
        let seen = reopened(&library)
            .await
            .inspect(&plan.evidence.id)
            .await
            .unwrap();
        assert!(seen.journal.restored_at_ms.is_none());
        assert_eq!(seen.journal.restoring_at_ms.is_some(), moved);
        assert_eq!(seed.path.exists(), moved);
        sqlx::raw_sql(&format!("DROP TRIGGER fixture_failure_{column}"))
            .execute(&library.pool)
            .await
            .unwrap();
    }
    restoration(&library)
        .await
        .restore(approval(&plan), NOW + 2)
        .await
        .unwrap();
}

#[tokio::test]
async fn reconciliation_certifies_transferred_evidence_and_restore_handles_pending_tail() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    let holder = intent(&library, &plan).await;
    let ticket = holder
        .prepare_move(&*library.store, 0, NOW + 2)
        .await
        .unwrap();
    drop(holder);
    let pre_move = ticket
        .with_move(library.store.clone(), NOW + 3, |access| async move {
            access.stage().await.unwrap();
            AudioMoveResult::NeedsAttention
        })
        .await
        .unwrap();
    assert_eq!(pre_move.state, AudioRecoveryState::NeedsAttention);
    let service = restoration(&library).await;
    let reconciled = service
        .reconcile_staged(approval(&plan), NOW + 4)
        .await
        .unwrap();
    assert_eq!(reconciled.entries[0].state, AudioRecoveryState::Staged);
    assert_eq!(reconciled.entries[1].state, AudioRecoveryState::Pending);
    assert_eq!(
        service
            .reconcile_staged(approval(&plan), NOW + 5)
            .await
            .unwrap(),
        reconciled
    );
    service.restore(approval(&plan), NOW + 6).await.unwrap();
}

#[tokio::test]
async fn detached_caller_keeps_restore_ownership_until_receipt_commit() {
    use super::locked_audio_review::{PausePoint, pause_adapter};
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    service(&library)
        .stage_approved(approval(&plan), NOW)
        .await
        .unwrap();
    let (adapter, entered, resume) = pause_adapter(&library, PausePoint::AfterRestore);
    let worker = AudioRestorationService::new(library.store.clone(), adapter);
    let approved = approval(&plan);
    let task = tokio::spawn(async move { worker.restore(approved, NOW + 1).await });
    wait_entered(&entered).await;
    task.abort();
    assert!(seed.path.exists());
    let gate = StorageGate::for_database(&library.database).unwrap();
    assert!(gate.acquire(false).await.is_err());
    resume.send(()).unwrap();
    let reader = reopened(&library).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if reader
                .journal(&plan.evidence.id)
                .await
                .unwrap()
                .restored_at_ms
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn new_enrollment_during_inspection_prevents_restoration() {
    use super::locked_audio_review::{PausePoint, pause_adapter};
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    service(&library)
        .stage_approved(approval(&plan), NOW)
        .await
        .unwrap();
    let (adapter, entered, resume) = pause_adapter(&library, PausePoint::RecoveryPayload);
    let worker = AudioRestorationService::new(library.store.clone(), adapter);
    let approved = approval(&plan);
    let task = tokio::spawn(async move { worker.restore(approved, NOW + 1).await });
    wait_entered(&entered).await;
    library.profile().await;
    library.enroll(&seed).await;
    resume.send(()).unwrap();
    assert!(matches!(
        task.await.unwrap(),
        Err(RecoverOwnedAudioError::Inspection(
            InspectAudioRecoveryError::ChangedDuringInspection { .. }
        ))
    ));
    assert!(matches!(
        restoration(&library)
            .await
            .restore(approval(&plan), NOW + 2)
            .await,
        Err(RecoverOwnedAudioError::DependenciesChanged)
    ));
    assert!(!seed.path.exists());
    let selected = reopened(&library)
        .await
        .inspect(&plan.evidence.id)
        .await
        .unwrap();
    assert!(selected.journal.restoring_at_ms.is_none());
    assert_eq!(
        selected.tracks[0].location(),
        AudioRecoveryLocation::StagingOnly
    );
}

#[tokio::test]
async fn original_only_moving_entry_can_be_restored_without_creating_payload_directories() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let held = intent(&library, &plan).await;
    let ticket = held
        .prepare_move(&*library.store, 0, NOW + 2)
        .await
        .unwrap();
    drop(ticket);
    drop(held);
    assert!(matches!(
        restoration(&library)
            .await
            .reconcile_staged(approval(&plan), NOW + 3)
            .await,
        Err(RecoverOwnedAudioError::UnsafeTrack {
            ordinal: 0,
            location: AudioRecoveryLocation::OriginalOnly
        })
    ));
    restoration(&library)
        .await
        .restore(approval(&plan), NOW + 4)
        .await
        .unwrap();
    assert!(seed.path.is_file());
    assert!(!library.root.join(".owned-audio-recovery").exists());
}

#[tokio::test]
async fn populated_upgrades_preserve_intents_and_recovery_entries() {
    use sqlx::migrate::Migrator;
    use std::borrow::Cow;

    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    service(&library)
        .stage_approved(approval(&plan), NOW)
        .await
        .unwrap();
    let before = reopened(&library)
        .await
        .journal(&plan.evidence.id)
        .await
        .unwrap();

    for version in [19, 20, 21] {
        let previous = tempfile::tempdir().unwrap();
        let path = previous.path().join("fixture.db");
        create_empty(&path).await.unwrap();
        let pool = open_existing(&path).await.unwrap();
        Migrator {
            migrations: Cow::Owned(
                sqlx::migrate!("./migrations")
                    .iter()
                    .filter(|m| m.version <= version)
                    .cloned()
                    .collect(),
            ),
            ..Migrator::DEFAULT
        }
        .run(&pool)
        .await
        .unwrap();
        let view = library.store.detail(&seed.id).await.unwrap().unwrap();
        let old_store = SqliteStore::new(pool.clone());
        old_store
            .import(&ImportBundle {
                recording: view.recording,
                tracks: vec![],
                segments: vec![],
                original: json!({}),
                warnings: vec![],
            })
            .await
            .unwrap();
        let evidence = serde_json::to_string(&before.evidence).unwrap();
        sqlx::query("INSERT INTO owned_audio_removal_plans (id, recording_id, evidence, digest) VALUES (?1, ?2, ?3, ?4)")
        .bind(&plan.evidence.id).bind(&seed.id).bind(&evidence).bind(&plan.digest)
        .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO owned_audio_removal_intents (plan_id, recording_id, evidence, reviewed_digest, intended_at_ms) VALUES (?1, ?2, ?3, ?4, ?5)")
        .bind(&plan.evidence.id).bind(&seed.id).bind(&evidence).bind(&plan.digest).bind(before.intended_at_ms)
        .execute(&pool).await.unwrap();
        sqlx::query("UPDATE owned_audio_recovery_entries SET state = 'staged', updated_at_ms = ?2 WHERE plan_id = ?1")
        .bind(&plan.evidence.id).bind(before.entries[0].updated_at_ms)
        .execute(&pool).await.unwrap();
        let mut expected = before.clone();
        if version == 21 {
            let track = library
                .store
                .detail(&seed.id)
                .await
                .unwrap()
                .unwrap()
                .tracks
                .remove(0);
            let data = serde_json::to_string(&track).unwrap();
            sqlx::query("INSERT INTO tracks(id, recording_id, data) VALUES (?1, ?2, ?3)")
                .bind(&track.id)
                .bind(&seed.id)
                .bind(data)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(
                "UPDATE owned_audio_removal_intents SET settled_at_ms = ?2 WHERE plan_id = ?1",
            )
            .bind(&plan.evidence.id)
            .bind(NOW + 2)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("UPDATE tracks SET data = json_set(data, '$.path', '', '$.available', json('false'),
                '$.size_bytes', NULL, '$.modified_unix_ms', NULL,
                '$.provenance.intentional_removal_plan_id', ?2) WHERE id = ?1")
                .bind(&track.id).bind(&plan.evidence.id).execute(&pool).await.unwrap();
            expected.settled_at_ms = Some(NOW + 2);
        }
        pool.close().await;
        migrate(&path).await.unwrap();
        let pool = open_existing(&path).await.unwrap();
        let after = SqliteStore::new(pool.clone())
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(expected, after);
        if version == 21 {
            let store = SqliteStore::new(pool.clone());
            let track = store
                .detail(&seed.id)
                .await
                .unwrap()
                .unwrap()
                .tracks
                .remove(0);
            assert_eq!(
                track.intentional_removal_plan_id(),
                Some(plan.evidence.id.as_str())
            );
            assert_eq!(
                store.audio_recovery_intents(None, 5).await.unwrap().len(),
                1
            );
        }
        let invalid: Vec<(String, Option<i64>, String, i64)> =
            sqlx::query_as("PRAGMA foreign_key_check")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert!(invalid.is_empty());
    }
}
