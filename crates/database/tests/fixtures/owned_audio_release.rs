use super::{
    locked_audio_review::{PausePoint, approval, pause_adapter, review, wait_entered},
    owned_audio_settlement::{locking, settlement, stage, staging_path},
    *,
};
use jesinia_application::{LibraryQueries, storage::content::removal::*};
use jesinia_infrastructure::storage::LocalAudioPayloadRelease;
use tokio::sync::Semaphore;

async fn settled(library: &Library, two: bool) -> (Seed, AudioRemovalPlan) {
    let seed = library.seed_sources(A, None, &TEXT, None, two).await;
    let plan = review(library, &seed).await;
    stage(library, &plan).await;
    settlement(library)
        .settle(approval(&plan), NOW + 1)
        .await
        .unwrap();
    (seed, plan)
}

async fn service(library: &Library) -> AudioPayloadReleaseService<SqliteStore> {
    AudioPayloadReleaseService::new(
        Arc::new(SqliteStore::new(
            open_existing(&library.database).await.unwrap(),
        )),
        locking(library),
    )
}

async fn journal(library: &Library, plan: &AudioRemovalPlan) -> AudioRemovalJournal {
    SqliteStore::new(open_read_only(&library.database).await.unwrap())
        .audio_removal_journal(&plan.evidence.id)
        .await
        .unwrap()
        .unwrap()
}

struct NoAction;
#[async_trait::async_trait]
impl AudioPayloadReleaseAction for NoAction {
    async fn release(&self, _: AudioPayloadReleaseAccess<'_>) -> Result<(), CapabilityError> {
        panic!("a recovery observation or receipt must not issue an action")
    }
}

#[derive(Clone, Copy)]
enum FakeBehavior {
    FailureBeforeMove,
    MoveThenFail,
    MoveThenSucceed,
    LeavePresent,
}

struct FakeRelease {
    store: Arc<SqliteStore>,
    sink: PathBuf,
    behavior: FakeBehavior,
    calls: AtomicUsize,
}

fn fake(library: &Library, label: &str, behavior: FakeBehavior) -> Arc<FakeRelease> {
    Arc::new(FakeRelease {
        store: library.store.clone(),
        sink: library.root.join(format!("fixture-holding-{label}")),
        behavior,
        calls: AtomicUsize::new(0),
    })
}

#[async_trait::async_trait]
impl AudioPayloadReleaseAction for FakeRelease {
    async fn release(&self, access: AudioPayloadReleaseAccess<'_>) -> Result<(), CapabilityError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let observed = self
            .store
            .audio_removal_journal(&access.evidence().id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(observed.payload_releases.last(), Some(access.intent()));
        if matches!(self.behavior, FakeBehavior::FailureBeforeMove) {
            return Err(CapabilityError::message("fixture stopped after intent"));
        }
        if matches!(self.behavior, FakeBehavior::LeavePresent) {
            return Ok(());
        }
        // Simulate absence by parking the synthetic file. The fixture never
        // unlinks a payload or invokes the future native release adapter.
        let source = Path::new(&access.evidence().scope.canonical_root)
            .join(&access.staged_entry().staging_relative_path);
        assert!(!self.sink.exists());
        fs::rename(source, &self.sink).map_err(CapabilityError::new)?;
        if matches!(self.behavior, FakeBehavior::MoveThenFail) {
            return Err(CapabilityError::message(
                "fixture stopped before action acknowledgement",
            ));
        }
        Ok(())
    }
}

#[tokio::test]
async fn exact_retries_preserve_mixed_outcomes_and_retire_only_the_final_reservation() {
    let library = Library::new().await;
    let (seed, plan) = settled(&library, true).await;
    let before = library
        .store
        .detail(&seed.id)
        .await
        .unwrap()
        .unwrap()
        .tracks;
    let inspect = AudioRecoveryService::new(library.store.clone(), locking(&library));
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 1, NOW + 2, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::OutOfOrder)
    ));
    let first = fake(&library, "first", FakeBehavior::MoveThenSucceed);
    let progress = service(&library)
        .await
        .release_track(approval(&plan), 0, NOW + 2, first.clone())
        .await
        .unwrap();
    assert_eq!(first.calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        progress.track.completion.unwrap().outcome,
        AudioPayloadReleaseOutcome::VerifiedUnlink
    );
    assert!(progress.released_at_ms.is_none());
    assert_eq!(inspect.discover(None, 5).await.unwrap().intents.len(), 1);
    let second = fake(&library, "second", FakeBehavior::MoveThenFail);
    assert!(
        service(&library)
            .await
            .release_track(approval(&plan), 1, NOW + 3, second)
            .await
            .is_err()
    );
    assert!(
        journal(&library, &plan).await.payload_releases[1]
            .completion
            .is_none()
    );

    let resumed = service(&library)
        .await
        .release_track(approval(&plan), 1, NOW + 4, Arc::new(NoAction))
        .await
        .unwrap();
    assert_eq!(
        resumed.track.completion.unwrap().outcome,
        AudioPayloadReleaseOutcome::AbsenceAfterIntent
    );
    assert_eq!(resumed.released_at_ms, Some(NOW + 4));
    for _ in 0..2 {
        assert_eq!(
            service(&library)
                .await
                .release_track(approval(&plan), 1, NOW + 9, Arc::new(NoAction))
                .await
                .unwrap(),
            resumed
        );
    }
    let mut wrong = approval(&plan);
    wrong.reviewed_digest.replace_range(..1, "x");
    assert!(
        service(&library)
            .await
            .release_track(wrong, 1, NOW + 9, Arc::new(NoAction))
            .await
            .is_err()
    );
    assert!(inspect.discover(None, 5).await.unwrap().intents.is_empty());
    assert_eq!(
        inspect
            .journal(&plan.evidence.id)
            .await
            .unwrap()
            .settled_at_ms,
        Some(NOW + 1)
    );
    let reserved: bool = sqlx::query_scalar(include_str!(
        "../../src/storage/has_owned_audio_removal_intent.sql"
    ))
    .bind(&seed.id)
    .fetch_one(&library.pool)
    .await
    .unwrap();
    assert!(!reserved);
    assert_eq!(
        library
            .store
            .detail(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .tracks,
        before
    );
    assert!(sqlx::query("UPDATE tracks SET data = json_set(data, '$.path', ?2, '$.available', json('true')) WHERE id = ?1")
        .bind(&seed.track).bind(first.sink.to_str().unwrap()).execute(&library.pool).await.is_err());
    assert!(first.sink.is_file());
    assert!(library.root.join("fixture-holding-second").is_file());
    assert!(matches!(
        AudioRestorationService::new(library.store.clone(), locking(&library))
            .restore(approval(&plan), NOW + 10)
            .await,
        Err(RecoverOwnedAudioError::AlreadySettled)
    ));
}

#[tokio::test]
async fn before_intent_failures_and_unexplained_absence_never_provide_an_action() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    stage(&library, &plan).await;
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 1, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::NotSettled)
    ));
    settlement(&library)
        .settle(approval(&plan), NOW + 1)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TRIGGER fixture_reject_intent BEFORE INSERT ON owned_audio_payload_releases
        BEGIN SELECT RAISE(ABORT, 'fixture fault before intent'); END",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 2, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::Persistence(_))
    ));
    assert!(journal(&library, &plan).await.payload_releases.is_empty());
    sqlx::raw_sql("DROP TRIGGER fixture_reject_intent")
        .execute(&library.pool)
        .await
        .unwrap();
    let source = staging_path(&library, &plan, 0);
    fs::rename(source, library.root.join("fixture-held-before-intent")).unwrap();
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 3, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::Recovery(
            RecoverOwnedAudioError::UnsafeTrack {
                location: AudioRecoveryLocation::Missing,
                ..
            }
        ))
    ));
    assert!(journal(&library, &plan).await.payload_releases.is_empty());
}

#[tokio::test]
async fn retry_present_after_intent_and_failed_terminal_writer_require_fresh_checks() {
    let library = Library::new().await;
    let (_, plan) = settled(&library, false).await;
    let stopped = fake(&library, "unmoved", FakeBehavior::FailureBeforeMove);
    assert!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 2, stopped.clone())
            .await
            .is_err()
    );
    let first = journal(&library, &plan).await.payload_releases.remove(0);
    assert!(first.completion.is_none());
    assert!(staging_path(&library, &plan, 0).exists());

    let wrongly_acknowledged = fake(&library, "still-present", FakeBehavior::LeavePresent);
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 3, wrongly_acknowledged)
            .await,
        Err(ReleaseOwnedAudioPayloadError::Files(_))
    ));

    sqlx::raw_sql("CREATE TRIGGER fixture_reject_terminal BEFORE UPDATE OF released_at_ms
        ON owned_audio_removal_intents BEGIN SELECT RAISE(ABORT, 'fixture fault after outcome'); END")
        .execute(&library.pool).await.unwrap();
    let moved = fake(&library, "moved", FakeBehavior::MoveThenSucceed);
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 4, moved.clone())
            .await,
        Err(ReleaseOwnedAudioPayloadError::Persistence(_))
    ));
    assert!(!staging_path(&library, &plan, 0).exists());
    assert_eq!(journal(&library, &plan).await.payload_releases, [first]);
    sqlx::raw_sql("DROP TRIGGER fixture_reject_terminal")
        .execute(&library.pool)
        .await
        .unwrap();
    let done = service(&library)
        .await
        .release_track(approval(&plan), 0, NOW + 5, Arc::new(NoAction))
        .await
        .unwrap();
    assert_eq!(
        done.track.completion.unwrap().outcome,
        AudioPayloadReleaseOutcome::AbsenceAfterIntent
    );
    assert!(moved.sink.exists());
}

#[tokio::test]
async fn replaced_payload_and_replaced_empty_staging_parent_never_get_credit() {
    use std::os::unix::fs::DirBuilderExt;
    let library = Library::new().await;
    let (_, plan) = settled(&library, false).await;
    let stop = fake(&library, "stop", FakeBehavior::FailureBeforeMove);
    assert!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 2, stop)
            .await
            .is_err()
    );
    let staging = staging_path(&library, &plan, 0);
    let parent = staging.parent().unwrap();
    let moved_parent = parent.with_file_name("fixture-held-parent");
    fs::rename(parent, &moved_parent).unwrap();
    fs::DirBuilder::new().mode(0o700).create(parent).unwrap();
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 3, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::ChangedParents)
    ));

    fs::write(&staging, b"fixture replacement").unwrap();
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 4, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::Recovery(
            RecoverOwnedAudioError::UnsafeTrack { .. }
        ))
    ));
    assert_eq!(fs::read(staging).unwrap(), b"fixture replacement");
    assert!(moved_parent.join("0").is_file());
    assert!(
        journal(&library, &plan).await.payload_releases[0]
            .completion
            .is_none()
    );
}

#[tokio::test]
async fn fresh_dependencies_and_revisions_can_block_an_existing_intent() {
    let library = Library::new().await;
    let (seed, plan) = settled(&library, false).await;
    let stop = fake(&library, "stop", FakeBehavior::FailureBeforeMove);
    assert!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 2, stop)
            .await
            .is_err()
    );
    let (adapter, entered, resume) = pause_adapter(&library, PausePoint::RecoveryPayload);
    let paused = AudioPayloadReleaseService::new(library.store.clone(), adapter);
    let approved = approval(&plan);
    let job = tokio::spawn(async move {
        paused
            .release_track(approved, 0, NOW + 3, Arc::new(NoAction))
            .await
    });
    wait_entered(&entered).await;
    ContentRetentionService::new(library.store.clone(), library.store.clone())
        .set_protection(SetContentProtectionInput {
            recording_id: seed.id.clone(),
            keep_indefinitely: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    resume.send(()).unwrap();
    assert!(matches!(
        job.await.unwrap(),
        Err(ReleaseOwnedAudioPayloadError::Inspection(
            InspectAudioRecoveryError::ChangedDuringInspection { .. }
        ))
    ));
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 4, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::Recovery(
            RecoverOwnedAudioError::DependenciesChanged
        ))
    ));
    assert!(staging_path(&library, &plan, 0).is_file());
}

struct PausedRelease {
    entered: Arc<Semaphore>,
    resume: Arc<Semaphore>,
    action: Arc<dyn AudioPayloadReleaseAction>,
}

#[async_trait::async_trait]
impl AudioPayloadReleaseAction for PausedRelease {
    async fn release(&self, access: AudioPayloadReleaseAccess<'_>) -> Result<(), CapabilityError> {
        self.entered.add_permits(1);
        self.resume.acquire().await.unwrap().forget();
        self.action.release(access).await
    }
}

#[tokio::test]
async fn competing_approval_and_dropped_caller_do_not_release_worker_guards() {
    let library = Library::new().await;
    let (_, plan) = settled(&library, false).await;
    let entered = Arc::new(Semaphore::new(0));
    let resume = Arc::new(Semaphore::new(0));
    let action = Arc::new(PausedRelease {
        entered: entered.clone(),
        resume: resume.clone(),
        action: fake(&library, "paused", FakeBehavior::MoveThenSucceed),
    });
    let first = service(&library).await;
    let approved = approval(&plan);
    let job = tokio::spawn(async move { first.release_track(approved, 0, NOW + 2, action).await });
    wait_entered(&entered).await;
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 3, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::Inspection(
            InspectAudioRecoveryError::Acquire(AcquireAudioRemovalLocksError::Busy(_))
        ))
    ));
    job.abort();
    let gate =
        jesinia_infrastructure::cleanup::StorageGate::for_database(&library.database).unwrap();
    assert!(gate.acquire(false).await.is_err());
    resume.add_permits(1);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while journal(&library, &plan).await.released_at_ms.is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn second_writer_rejects_generation_change_after_durable_release_intent() {
    let library = Library::new().await;
    let (_, plan) = settled(&library, false).await;
    sqlx::raw_sql(
        "CREATE TRIGGER fixture_advance_generation AFTER INSERT ON owned_audio_payload_releases
         BEGIN UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1; END",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 2, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::Recovery(
            RecoverOwnedAudioError::StaleInspection
        ))
    ));
    assert!(staging_path(&library, &plan, 0).is_file());
    let pending = journal(&library, &plan).await.payload_releases.remove(0);
    assert!(pending.completion.is_none());
    let mover = fake(&library, "fresh-writer", FakeBehavior::MoveThenSucceed);
    let receipt = service(&library)
        .await
        .release_track(approval(&plan), 0, NOW + 3, mover.clone())
        .await
        .unwrap();
    assert_eq!(receipt.track.intended_at_ms, pending.intended_at_ms);
    assert_eq!(mover.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn saved_alias_to_the_staged_payload_blocks_release() {
    let library = Library::new().await;
    let (_, plan) = settled(&library, false).await;
    let stage = staging_path(&library, &plan, 0);
    library.seed(B, Some(&stage), &TEXT).await;
    assert!(matches!(
        service(&library)
            .await
            .release_track(
                approval(&plan),
                0,
                NOW + 2,
                Arc::new(LocalAudioPayloadRelease)
            )
            .await,
        Err(ReleaseOwnedAudioPayloadError::Recovery(
            RecoverOwnedAudioError::DependenciesChanged
        ))
    ));
    assert!(stage.is_file());
    assert!(journal(&library, &plan).await.payload_releases.is_empty());
}

struct UnexpectedPlayback;
#[async_trait::async_trait]
impl jesinia_application::AudioPlayback for UnexpectedPlayback {
    async fn play(&self, _: &AudioTrack, _: i64, _: i64) -> Result<(), CapabilityError> {
        panic!("removed audio reached playback")
    }

    async fn play_from(&self, _: &AudioTrack, _: i64) -> Result<(), CapabilityError> {
        panic!("removed audio reached playback")
    }
}

#[tokio::test]
async fn native_lifecycle_releases_exact_tracks_and_preserves_transcript_and_tombstones() {
    use jesinia_application::{
        PlayAudioError, PlayAudioInput, PlaybackService, storage::StorageQueries,
    };
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let other = library.seed(B, None, &TEXT).await;
    library
        .store
        .rename(&seed.id, "Native fixture title")
        .await
        .unwrap();
    library
        .store
        .correct(
            &Correction {
                id: "kept-release-edit".into(),
                segment_id: format!("{}-0", seed.run),
                replacement_text: Some("Retained fixture correction".into()),
                profile_id: None,
                action: "text".into(),
                created_at: THEN.into(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    let before = library.store.detail(&seed.id).await.unwrap().unwrap();
    assert!(!before.segments.is_empty());
    assert!(!before.corrections.is_empty());
    let plan = review(&library, &seed).await;
    stage(&library, &plan).await;
    settlement(&library)
        .settle(approval(&plan), NOW + 1)
        .await
        .unwrap();
    let first_path = staging_path(&library, &plan, 0);
    let second_path = staging_path(&library, &plan, 1);
    let first_inode = fs::File::open(&first_path).unwrap();
    let second_inode = fs::File::open(&second_path).unwrap();

    let mut receipts = Vec::new();
    for (ordinal, pinned) in [(0, &first_inode), (1, &second_inode)] {
        let step = service(&library)
            .await
            .release_track(
                approval(&plan),
                ordinal,
                NOW + 2 + i64::from(ordinal),
                Arc::new(LocalAudioPayloadRelease),
            )
            .await
            .unwrap();
        assert_eq!(
            step.track.completion.unwrap().outcome,
            AudioPayloadReleaseOutcome::VerifiedUnlink
        );
        assert_eq!(pinned.metadata().unwrap().nlink(), 0);
        assert!(!staging_path(&library, &plan, ordinal).exists());
        assert_eq!(step.released_at_ms.is_some(), ordinal == 1);
        receipts.push(step);
        if ordinal == 0 {
            assert_eq!(second_inode.metadata().unwrap().nlink(), 1);
            assert!(second_path.exists());
        }
    }
    // Open descriptors deliberately remain pinned. Unlink evidence alone
    // cannot establish freed filesystem blocks.
    assert!(first_inode.metadata().unwrap().len() > 0);
    assert!(second_inode.metadata().unwrap().len() > 0);

    let reread = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let read = AudioRecoveryService::new(reread.clone(), locking(&library));
    assert!(read.discover(None, 8).await.unwrap().intents.is_empty());
    let durable = read.journal(&plan.evidence.id).await.unwrap();
    assert_eq!(durable.payload_releases.len(), 2);
    assert_eq!(durable.released_at_ms, Some(NOW + 3));
    assert_eq!(
        service(&library)
            .await
            .release_track(approval(&plan), 1, NOW + 9, Arc::new(NoAction))
            .await
            .unwrap(),
        receipts[1]
    );

    let detail = reread.detail(&seed.id).await.unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(detail.recording).unwrap(),
        serde_json::to_value(before.recording).unwrap()
    );
    assert_eq!(
        serde_json::to_value(detail.segments).unwrap(),
        serde_json::to_value(before.segments).unwrap()
    );
    assert_eq!(
        serde_json::to_value(detail.corrections).unwrap(),
        serde_json::to_value(before.corrections).unwrap()
    );
    assert!(detail.tracks.iter().all(|track| !track.available
        && track.path.is_empty()
        && track.intentional_removal_plan_id() == Some(&*plan.evidence.id)));
    assert!(other.path.is_file());
    let refs = reread.storage_audio().await.unwrap();
    assert!(refs.iter().all(|r| r.recording_id != seed.id));
    assert!(refs.iter().any(|r| r.recording_id == other.id));
    assert!(sqlx::query("UPDATE tracks SET data = json_set(data, '$.path', ?2, '$.available', json('true')) WHERE id = ?1")
        .bind(&seed.track).bind(other.path.to_str().unwrap()).execute(&library.pool).await.is_err());
    let playback = PlaybackService::new(reread, Arc::new(UnexpectedPlayback));
    assert!(matches!(
        playback
            .play(PlayAudioInput {
                recording_id: seed.id,
                track_id: seed.track,
                start_ms: 0,
                duration_ms: 100,
            })
            .await,
        Err(PlayAudioError::Unavailable(_))
    ));
}

struct StopAfterNative;
#[async_trait::async_trait]
impl AudioPayloadReleaseAction for StopAfterNative {
    async fn release(&self, access: AudioPayloadReleaseAccess<'_>) -> Result<(), CapabilityError> {
        LocalAudioPayloadRelease.release(access).await?;
        Err(CapabilityError::message(
            "fixture stopped after native acknowledgement",
        ))
    }
}

#[tokio::test]
async fn native_unlink_without_receipt_reopens_as_observed_absence() {
    let library = Library::new().await;
    let (_, plan) = settled(&library, true).await;
    let path = staging_path(&library, &plan, 0);
    let stop_before = fake(&library, "native-stop", FakeBehavior::FailureBeforeMove);
    assert!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 2, stop_before)
            .await
            .is_err()
    );
    assert!(path.is_file());
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 3, Arc::new(StopAfterNative))
            .await,
        Err(ReleaseOwnedAudioPayloadError::Files(_))
    ));
    assert!(!path.exists());
    assert!(
        journal(&library, &plan).await.payload_releases[0]
            .completion
            .is_none()
    );
    let recovered = service(&library)
        .await
        .release_track(approval(&plan), 0, NOW + 4, Arc::new(NoAction))
        .await
        .unwrap();
    assert_eq!(
        recovered.track.completion.unwrap().outcome,
        AudioPayloadReleaseOutcome::AbsenceAfterIntent
    );
    assert!(recovered.released_at_ms.is_none());

    // Fail the actual COMMIT with a deferred foreign key, after the native
    // action and completion SQL have both run.
    sqlx::raw_sql(
        "CREATE TABLE fixture_commit_parent(id INTEGER PRIMARY KEY);
         CREATE TABLE fixture_commit_child(id INTEGER REFERENCES fixture_commit_parent(id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER fixture_fault_at_commit AFTER UPDATE OF released_at_ms ON owned_audio_removal_intents
         BEGIN INSERT INTO fixture_commit_child VALUES (42); END;",
    ).execute(&library.pool).await.unwrap();
    assert!(matches!(
        service(&library)
            .await
            .release_track(
                approval(&plan),
                1,
                NOW + 5,
                Arc::new(LocalAudioPayloadRelease)
            )
            .await,
        Err(ReleaseOwnedAudioPayloadError::Persistence(_))
    ));
    let pending = journal(&library, &plan).await;
    assert!(pending.released_at_ms.is_none());
    assert!(pending.payload_releases[1].completion.is_none());
    assert!(!staging_path(&library, &plan, 1).exists());
    sqlx::raw_sql("DROP TRIGGER fixture_fault_at_commit")
        .execute(&library.pool)
        .await
        .unwrap();
    let retired = service(&library)
        .await
        .release_track(approval(&plan), 1, NOW + 6, Arc::new(NoAction))
        .await
        .unwrap();
    assert_eq!(
        retired.track.completion.unwrap().outcome,
        AudioPayloadReleaseOutcome::AbsenceAfterIntent
    );
    assert_eq!(retired.released_at_ms, Some(NOW + 6));
}

#[derive(Clone, Copy)]
enum ChangeName {
    File,
    StagingParent,
    OriginalParent,
    Original,
    Link,
}

#[async_trait::async_trait]
impl AudioPayloadReleaseAction for ChangeName {
    async fn release(&self, access: AudioPayloadReleaseAccess<'_>) -> Result<(), CapabilityError> {
        use std::os::unix::fs::DirBuilderExt;
        let path = Path::new(&access.evidence().scope.canonical_root)
            .join(&access.staged_entry().staging_relative_path);
        let original = Path::new(&access.track().saved_path);
        match self {
            Self::File => {
                fs::rename(&path, path.with_extension("parked")).unwrap();
                fs::write(&path, b"synthetic replacement").unwrap();
            }
            Self::StagingParent => {
                let parent = path.parent().unwrap();
                let parked = parent.with_file_name("parked-fixture");
                fs::rename(parent, &parked).unwrap();
                fs::DirBuilder::new().mode(0o700).create(parent).unwrap();
                // The exact inode appears beneath a different parent.
                fs::rename(parked.join(path.file_name().unwrap()), &path).unwrap();
            }
            Self::OriginalParent => {
                let parent = original.parent().unwrap();
                fs::rename(parent, parent.with_extension("parked")).unwrap();
                fs::create_dir(parent).unwrap();
            }
            Self::Original => fs::write(original, b"synthetic occupied original").unwrap(),
            Self::Link => fs::hard_link(&path, path.with_extension("alias")).unwrap(),
        }
        LocalAudioPayloadRelease.release(access).await
    }
}

#[tokio::test]
async fn native_rechecks_file_links_and_both_parent_names_inside_the_action() {
    use ChangeName::*;
    for change in [File, StagingParent, OriginalParent, Original, Link] {
        let library = Library::new().await;
        let (_, plan) = settled(&library, false).await;
        let path = staging_path(&library, &plan, 0);
        let pinned = fs::File::open(&path).unwrap();
        assert!(matches!(
            service(&library)
                .await
                .release_track(approval(&plan), 0, NOW + 2, Arc::new(change))
                .await,
            Err(ReleaseOwnedAudioPayloadError::Files(_))
        ));
        assert!(path.is_file());
        assert!(pinned.metadata().unwrap().nlink() > 0);
        let pending = journal(&library, &plan).await;
        assert!(pending.released_at_ms.is_none());
        assert!(pending.payload_releases[0].completion.is_none());
    }
}

#[tokio::test]
async fn native_worker_excludes_competitors_until_release_is_durable() {
    let library = Library::new().await;
    let (_, plan) = settled(&library, false).await;
    let entered = Arc::new(Semaphore::new(0));
    let resume = Arc::new(Semaphore::new(0));
    let action = Arc::new(PausedRelease {
        entered: entered.clone(),
        resume: resume.clone(),
        action: Arc::new(LocalAudioPayloadRelease),
    });
    let open = service(&library).await;
    let approved = approval(&plan);
    let worker =
        tokio::spawn(async move { open.release_track(approved, 0, NOW + 2, action).await });
    wait_entered(&entered).await;
    assert!(matches!(
        service(&library)
            .await
            .release_track(approval(&plan), 0, NOW + 3, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::Inspection(
            InspectAudioRecoveryError::Acquire(AcquireAudioRemovalLocksError::Busy(_))
        ))
    ));
    resume.add_permits(1);
    let done = worker.await.unwrap().unwrap();
    assert_eq!(
        done.track.completion.unwrap().outcome,
        AudioPayloadReleaseOutcome::VerifiedUnlink
    );
    assert_eq!(done.released_at_ms, Some(NOW + 2));
    assert!(!staging_path(&library, &plan, 0).exists());
}

async fn seed_extra_references(library: &Library) {
    let extra = library.seed(B, None, &TEXT).await;
    let mut transaction = library.pool.begin().await.unwrap();
    for index in 0..AUDIO_REFERENCE_BATCH_SIZE {
        sqlx::query(
            "INSERT INTO tracks(id, recording_id, data) VALUES (?1, ?2, json_object('path', ?3))",
        )
        .bind(format!("unrelated-reference-{index:04}"))
        .bind(&extra.id)
        .bind(extra.path.to_str().unwrap())
        .execute(&mut *transaction)
        .await
        .unwrap();
    }
    transaction.commit().await.unwrap();
}

#[tokio::test]
async fn batch_release_measures_one_reference_walk_and_one_hash_per_present_track() {
    use super::locked_audio_review::count_recovery_inspections;
    for batch in [true, false] {
        let library = Library::new().await;
        let (seed, plan) = settled(&library, true).await;
        seed_extra_references(&library).await;
        let before = library.store.detail(&seed.id).await.unwrap().unwrap();
        let (adapter, cost) = count_recovery_inspections(&library);
        let release = AudioPayloadReleaseService::new(library.store.clone(), adapter);
        let action = Arc::new(LocalAudioPayloadRelease);
        if batch {
            let outcome = release
                .release_all_remaining(approval(&plan), NOW + 2, action)
                .await
                .unwrap();
            assert_eq!(outcome.tracks.len(), 2);
            assert!(outcome.stopped.is_none());
            assert_eq!(outcome.released_at_ms, Some(NOW + 2));
            let mut wrong = approval(&plan);
            wrong.reviewed_digest.replace_range(..1, "x");
            assert!(
                release
                    .release_all_remaining(wrong, NOW + 3, Arc::new(NoAction))
                    .await
                    .is_err()
            );
        } else {
            for ordinal in 0..2 {
                release
                    .release_track(approval(&plan), ordinal, NOW + 2, action.clone())
                    .await
                    .unwrap();
            }
        }
        let passes = if batch { 1 } else { 2 };
        assert_eq!(cost.acquisitions.load(Ordering::Relaxed), passes);
        assert_eq!(cost.payload_passes.load(Ordering::Relaxed), passes);
        assert_eq!(cost.reference_batches.load(Ordering::Relaxed), 2 * passes);
        assert_eq!(
            cost.reference_rows.load(Ordering::Relaxed),
            (AUDIO_REFERENCE_BATCH_SIZE + 1) * passes
        );
        assert_eq!(
            cost.verified_hashes.load(Ordering::Relaxed),
            if batch { 2 } else { 3 }
        );
        let once = plan
            .evidence
            .tracks
            .iter()
            .map(|track| track.logical_bytes as usize)
            .sum::<usize>();
        let repeated = if batch {
            0
        } else {
            plan.evidence.tracks[1].logical_bytes as usize
        };
        assert_eq!(cost.verified_bytes.load(Ordering::Relaxed), once + repeated);
        let receipt = release
            .release_all_remaining(approval(&plan), NOW + 9, Arc::new(NoAction))
            .await
            .unwrap();
        assert_eq!(receipt.released_at_ms, Some(NOW + 2));
        assert!(receipt.stopped.is_none());
        assert!(
            receipt
                .tracks
                .iter()
                .all(|entry| entry.completion.unwrap().outcome
                    == AudioPayloadReleaseOutcome::VerifiedUnlink)
        );
        assert_eq!(cost.payload_passes.load(Ordering::Relaxed), passes);
        assert_eq!(cost.reference_batches.load(Ordering::Relaxed), 2 * passes);
        let after = library.store.detail(&seed.id).await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(before.segments).unwrap(),
            serde_json::to_value(after.segments).unwrap()
        );
        assert_eq!(
            serde_json::to_value(before.recording).unwrap(),
            serde_json::to_value(after.recording).unwrap()
        );
        assert_eq!(before.tracks, after.tracks);
    }
}

#[tokio::test]
async fn batch_returns_committed_prefix_if_generation_changes_between_tracks() {
    use jesinia_application::storage::content::{
        ContentRetentionService, SetContentProtectionInput,
    };
    let library = Library::new().await;
    let (seed, plan) = settled(&library, true).await;
    // Make a dependency change visible atomically with the first track
    // receipt, before this invocation can open the next writer.
    sqlx::raw_sql(
        "CREATE TRIGGER fixture_protect_after_first AFTER UPDATE OF outcome ON owned_audio_payload_releases
         WHEN NEW.ordinal = 0 BEGIN
           INSERT INTO content_protection(recording_id, keep_indefinitely)
             SELECT recording_id, 1 FROM owned_audio_removal_intents WHERE plan_id = NEW.plan_id;
           UPDATE content_retention_policy SET revision = revision + 1 WHERE id = 1;
         END;",
    ).execute(&library.pool).await.unwrap();
    let action = Arc::new(LocalAudioPayloadRelease);
    let stopped = service(&library)
        .await
        .release_all_remaining(approval(&plan), NOW + 2, action.clone())
        .await
        .unwrap();
    assert!(matches!(
        stopped.stopped,
        Some(AudioPayloadReleaseStop {
            ordinal: 1,
            error: ReleaseOwnedAudioPayloadError::Recovery(RecoverOwnedAudioError::StaleInspection),
        })
    ));
    assert_eq!(stopped.tracks.len(), 1);
    assert_eq!(
        stopped.tracks[0].completion.unwrap().outcome,
        AudioPayloadReleaseOutcome::VerifiedUnlink
    );
    assert!(stopped.released_at_ms.is_none());
    assert!(!staging_path(&library, &plan, 0).exists());
    assert!(staging_path(&library, &plan, 1).exists());
    assert_eq!(
        journal(&library, &plan).await.payload_releases,
        stopped.tracks
    );
    assert!(matches!(
        service(&library)
            .await
            .release_all_remaining(approval(&plan), NOW + 3, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::Recovery(
            RecoverOwnedAudioError::DependenciesChanged
        ))
    ));
    ContentRetentionService::new(library.store.clone(), library.store.clone())
        .set_protection(SetContentProtectionInput {
            recording_id: seed.id,
            keep_indefinitely: false,
            expected_revision: 1,
        })
        .await
        .unwrap();
    let resumed = service(&library)
        .await
        .release_all_remaining(approval(&plan), NOW + 4, action)
        .await
        .unwrap();
    assert_eq!(resumed.tracks[0], stopped.tracks[0]);
    assert_eq!(resumed.released_at_ms, Some(NOW + 4));
}

struct InterruptSecond;
#[async_trait::async_trait]
impl AudioPayloadReleaseAction for InterruptSecond {
    async fn release(&self, access: AudioPayloadReleaseAccess<'_>) -> Result<(), CapabilityError> {
        let ordinal = access.intent().ordinal;
        LocalAudioPayloadRelease.release(access).await?;
        if ordinal == 1 {
            return Err(CapabilityError::message(
                "fixture stopped after the second unlink",
            ));
        }
        Ok(())
    }
}

#[tokio::test]
async fn batch_reopens_pending_intent_and_preserves_mixed_outcomes() {
    let library = Library::new().await;
    let (_, plan) = settled(&library, true).await;
    let stopped = service(&library)
        .await
        .release_all_remaining(approval(&plan), NOW + 2, Arc::new(InterruptSecond))
        .await
        .unwrap();
    assert!(matches!(
        stopped.stopped,
        Some(AudioPayloadReleaseStop {
            ordinal: 1,
            error: ReleaseOwnedAudioPayloadError::Files(_),
        })
    ));
    assert_eq!(stopped.tracks.len(), 2);
    assert!(stopped.tracks[1].completion.is_none());
    assert!(stopped.released_at_ms.is_none());
    assert_eq!(
        journal(&library, &plan).await.payload_releases,
        stopped.tracks
    );
    let resumed = service(&library)
        .await
        .release_all_remaining(approval(&plan), NOW + 3, Arc::new(NoAction))
        .await
        .unwrap();
    assert_eq!(resumed.tracks[0], stopped.tracks[0]);
    assert_eq!(
        resumed.tracks[1].intended_at_ms,
        stopped.tracks[1].intended_at_ms
    );
    assert_eq!(
        resumed.tracks[1].completion.unwrap().outcome,
        AudioPayloadReleaseOutcome::AbsenceAfterIntent
    );
    assert_eq!(resumed.released_at_ms, Some(NOW + 3));
    assert!(resumed.stopped.is_none());
}

struct PauseAfterFirstUnlink {
    entered: Arc<Semaphore>,
    resume: Arc<Semaphore>,
}

#[async_trait::async_trait]
impl AudioPayloadReleaseAction for PauseAfterFirstUnlink {
    async fn release(&self, access: AudioPayloadReleaseAccess<'_>) -> Result<(), CapabilityError> {
        let ordinal = access.intent().ordinal;
        LocalAudioPayloadRelease.release(access).await?;
        if ordinal == 0 {
            self.entered.add_permits(1);
            self.resume.acquire().await.unwrap().forget();
        }
        Ok(())
    }
}

#[tokio::test]
async fn batch_refuses_to_use_old_proof_for_a_concurrently_replaced_later_track() {
    let library = Library::new().await;
    let (_, plan) = settled(&library, true).await;
    let entered = Arc::new(Semaphore::new(0));
    let resume = Arc::new(Semaphore::new(0));
    let action = Arc::new(PauseAfterFirstUnlink {
        entered: entered.clone(),
        resume: resume.clone(),
    });
    let release = service(&library).await;
    let approved = approval(&plan);
    let task = tokio::spawn(async move {
        release
            .release_all_remaining(approved, NOW + 2, action)
            .await
    });
    wait_entered(&entered).await;
    let second = staging_path(&library, &plan, 1);
    let parked = second.with_extension("original-fixture");
    fs::rename(&second, &parked).unwrap();
    fs::write(&second, b"other task-created bytes").unwrap();
    resume.add_permits(1);
    let stopped = task.await.unwrap().unwrap();
    assert!(matches!(
        stopped.stopped,
        Some(AudioPayloadReleaseStop {
            ordinal: 1,
            error: ReleaseOwnedAudioPayloadError::Files(_),
        })
    ));
    assert_eq!(stopped.tracks.len(), 1);
    assert_eq!(fs::read(&second).unwrap(), b"other task-created bytes");
    assert!(parked.is_file());
    let other = second.with_extension("replacement-fixture");
    fs::rename(&second, other).unwrap();
    fs::rename(parked, &second).unwrap();
    let resumed = service(&library)
        .await
        .release_all_remaining(approval(&plan), NOW + 3, Arc::new(LocalAudioPayloadRelease))
        .await
        .unwrap();
    assert_eq!(resumed.tracks[0], stopped.tracks[0]);
    assert_eq!(resumed.released_at_ms, Some(NOW + 3));
}

#[tokio::test]
async fn detached_batch_keeps_guards_until_both_tracks_have_durable_outcomes() {
    let library = Library::new().await;
    let (_, plan) = settled(&library, true).await;
    let entered = Arc::new(Semaphore::new(0));
    let resume = Arc::new(Semaphore::new(0));
    let action = Arc::new(PauseAfterFirstUnlink {
        entered: entered.clone(),
        resume: resume.clone(),
    });
    let release = service(&library).await;
    let approved = approval(&plan);
    let task = tokio::spawn(async move {
        release
            .release_all_remaining(approved, NOW + 2, action)
            .await
    });
    wait_entered(&entered).await;
    task.abort();
    assert!(matches!(
        service(&library)
            .await
            .release_all_remaining(approval(&plan), NOW + 3, Arc::new(NoAction))
            .await,
        Err(ReleaseOwnedAudioPayloadError::Inspection(
            InspectAudioRecoveryError::Acquire(AcquireAudioRemovalLocksError::Busy(_))
        ))
    ));
    resume.add_permits(1);
    let durable = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let receipt = journal(&library, &plan).await;
            if receipt.released_at_ms.is_some() {
                break receipt;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(durable.released_at_ms, Some(NOW + 2));
    assert!(
        durable
            .payload_releases
            .iter()
            .all(|entry| entry.completion.is_some())
    );
}
