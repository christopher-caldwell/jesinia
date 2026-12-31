use super::{
    locked_audio_review::{PausePoint, approval, pause_adapter, review, service, wait_entered},
    owned_audio_staging::intent,
    *,
};
use jesinia_application::{
    AudioPlayback, LibraryQueries, PlayAudioError, PlayAudioInput, PlaybackService,
    audio_locations::{
        AudioLocationService, AudioLocationWrites, RelinkAudioError, RelinkAudioInput,
    },
    processing::RunWrites,
    storage::content::removal::*,
};
use jesinia_infrastructure::storage::LocalAudioRemovalLocking;

pub(super) fn locking(library: &Library) -> Arc<LocalAudioRemovalLocking> {
    Arc::new(LocalAudioRemovalLocking::new(
        library.root.clone(),
        library.database.clone(),
    ))
}

pub(super) fn settlement(library: &Library) -> AudioLocatorSettlementService<SqliteStore> {
    AudioLocatorSettlementService::new(library.store.clone(), locking(library))
}

pub(super) fn staging_path(library: &Library, plan: &AudioRemovalPlan, ordinal: u32) -> PathBuf {
    library.root.join(AudioRemovalJournal::staging_path(
        &plan.evidence.id,
        ordinal,
    ))
}

pub(super) async fn stage(library: &Library, plan: &AudioRemovalPlan) {
    let result = service(library)
        .stage_approved(approval(plan), NOW)
        .await
        .unwrap();
    assert_eq!(result.staged_tracks, plan.evidence.tracks.len());
}

struct NoPlayback;
#[async_trait::async_trait]
impl AudioPlayback for NoPlayback {
    async fn play(&self, _: &AudioTrack, _: i64, _: i64) -> Result<(), CapabilityError> {
        panic!("settled locator reached playback adapter");
    }
    async fn play_from(&self, _: &AudioTrack, _: i64) -> Result<(), CapabilityError> {
        panic!("settled locator reached continuous playback adapter");
    }
}

#[tokio::test]
async fn exact_settlement_reopens_and_preserves_content_and_payloads() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let other = library.seed(B, None, &TEXT).await;
    library
        .store
        .rename(&seed.id, "Saved fixture title")
        .await
        .unwrap();
    library
        .store
        .correct(
            &Correction {
                id: "fixture-kept-edit".into(),
                segment_id: format!("{}-0", seed.run),
                replacement_text: Some("Kept correction".into()),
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
    sqlx::query("INSERT INTO meeting_notes_revisions(id, recording_id, data) VALUES ('fixture-notes', ?1, ?2)")
        .bind(&seed.id).bind(r#"{"fixture":"Kept notes"}"#).execute(&library.pool).await.unwrap();

    let mut before =
        serde_json::to_value(library.store.detail(&seed.id).await.unwrap().unwrap()).unwrap();
    let original_tracks = library
        .store
        .detail(&seed.id)
        .await
        .unwrap()
        .unwrap()
        .tracks;
    let other_before =
        serde_json::to_value(library.store.detail(&other.id).await.unwrap()).unwrap();
    let plan = review(&library, &seed).await;
    stage(&library, &plan).await;
    let receipt = settlement(&library)
        .settle(approval(&plan), NOW + 1)
        .await
        .unwrap();

    let store = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let replay = AudioLocatorSettlementService::new(store.clone(), locking(&library));
    assert_eq!(
        replay.settle(approval(&plan), NOW + 4).await.unwrap(),
        receipt
    );
    let mut wrong = approval(&plan);
    wrong.reviewed_digest.replace_range(0..1, "x");
    assert!(matches!(
        replay.settle(wrong, NOW + 4).await,
        Err(RecoverOwnedAudioError::JournalConflict)
    ));

    let read = AudioRecoveryService::new(store.clone(), locking(&library));
    let report = read.inspect(&plan.evidence.id).await.unwrap();
    assert!(report.dependencies.locators_cleared);
    assert!(!report.dependencies.locators_changed);
    assert_eq!(report.journal.settled_at_ms, Some(receipt.settled_at_ms));
    assert_eq!(read.discover(None, 8).await.unwrap().intents.len(), 1);
    for (entry, track) in report.journal.entries.iter().zip(&plan.evidence.tracks) {
        let file = staging_path(&library, &plan, entry.ordinal);
        assert_eq!(fs::metadata(file).unwrap().ino(), track.identity.inode);
        assert!(!Path::new(&track.saved_path).exists());
    }
    assert!(
        report
            .tracks
            .iter()
            .all(|track| track.location() == AudioRecoveryLocation::StagingOnly)
    );
    assert!(matches!(
        AudioRestorationService::new(store.clone(), locking(&library))
            .restore(approval(&plan), NOW + 5)
            .await,
        Err(RecoverOwnedAudioError::AlreadySettled)
    ));

    let detail = store.detail(&seed.id).await.unwrap().unwrap();
    for track in &detail.tracks {
        assert_eq!(
            track.intentional_removal_plan_id(),
            Some(plan.evidence.id.as_str())
        );
        assert!(!track.available);
        assert_eq!(track.path, "");
        assert!(track.size_bytes.is_none() && track.modified_unix_ms.is_none());
        let prior = original_tracks
            .iter()
            .find(|prior| prior.id == track.id)
            .unwrap();
        assert_eq!(track.start_offset_ms, prior.start_offset_ms);
        assert_eq!(track.duration_ms, prior.duration_ms);
    }
    let mut after = serde_json::to_value(&detail).unwrap();
    before.as_object_mut().unwrap().remove("tracks");
    after.as_object_mut().unwrap().remove("tracks");
    assert_eq!(after, before);
    assert_eq!(
        serde_json::to_value(store.detail(&other.id).await.unwrap()).unwrap(),
        other_before
    );
    let notes: String =
        sqlx::query_scalar("SELECT data FROM meeting_notes_revisions WHERE id = 'fixture-notes'")
            .fetch_one(&library.pool)
            .await
            .unwrap();
    assert_eq!(notes, r#"{"fixture":"Kept notes"}"#);
    let playback = PlaybackService::new(store.clone(), Arc::new(NoPlayback));
    let result = playback
        .play(PlayAudioInput {
            recording_id: seed.id.clone(),
            track_id: seed.track.clone(),
            start_ms: 0,
            duration_ms: 100,
        })
        .await;
    assert!(
        matches!(result, Err(PlayAudioError::Unavailable(reason)) if reason.contains("intentionally"))
    );
    assert!(matches!(
        playback.play_from(&seed.id, &seed.track, 0).await,
        Err(PlayAudioError::Unavailable(_))
    ));

    let old = detail
        .tracks
        .iter()
        .find(|track| track.id == seed.track)
        .unwrap();
    let mut resurrected = old.clone();
    resurrected.path = seed.path.to_string_lossy().into_owned();
    resurrected.available = true;
    assert!(!matches!(
        store.replace_locator(old, &resurrected).await,
        Ok(true)
    ));
    assert!(sqlx::query("UPDATE tracks SET data = json_set(data, '$.path', ?2, '$.available', json('true')) WHERE id = ?1")
        .bind(&seed.track).bind(seed.path.to_str().unwrap()).execute(&library.pool).await.is_err());
    let relocator =
        AudioLocationService::new(store.clone(), store.clone(), Arc::new(LocalAudioIdentity));
    assert!(matches!(relocator.relink(RelinkAudioInput {
        recording_id: seed.id.clone(), track_id: seed.track, path: staging_path(&library, &plan, 0), dry_run: false,
    }).await, Err(RelinkAudioError::Conflict(reason)) if reason.contains("intentionally")));

    let prepared = ProcessingRun {
        id: uuid::Uuid::new_v4().to_string(),
        recording_id: seed.id.clone(),
        kind: "diarization".into(),
        model: "synthetic".into(),
        model_revision: "1".into(),
        started_at: THEN.into(),
        completed_at: None,
        status: "running".into(),
        configuration: json!({}),
        result: json!({}),
        error: None,
    };
    assert!(store.start(&prepared).await.is_err());

    let facts = ContentFactsService::new(store.clone())
        .page(input())
        .await
        .unwrap();
    let audio = ContentAudioService::new(
        store.clone(),
        Arc::new(LocalStorageInspection {
            root: library.root.clone(),
            database: library.database.clone(),
        }),
    )
    .page(&facts)
    .await
    .unwrap();
    let settled_tracks: Vec<_> = audio
        .inspection
        .tracks
        .iter()
        .filter(|track| track.reference.recording_id == seed.id)
        .collect();
    assert_eq!(settled_tracks.len(), 2);
    assert!(
        settled_tracks
            .iter()
            .all(|track| track.observation == AudioTrackObservation::IntentionallyRemoved)
    );

    let revision = store.current_content_audio_revision().await.unwrap();
    let ReadContentAudioReferences::Observed(refs) = store
        .content_audio_references(None, revision)
        .await
        .unwrap()
    else {
        panic!("settled snapshot went stale");
    };
    assert!(refs.references.iter().all(|r| r.recording_id != seed.id));
    assert!(refs.references.iter().any(|r| r.recording_id == other.id));
}

#[tokio::test]
async fn partial_or_unreconciled_operations_cannot_settle() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    let held = intent(&library, &plan).await;
    let ticket = held
        .prepare_move(&*library.store, 0, NOW + 2)
        .await
        .unwrap();
    drop(held);
    ticket
        .with_move(library.store.clone(), NOW + 3, |access| async move {
            access.stage().await.unwrap();
            AudioMoveResult::NeedsAttention
        })
        .await
        .unwrap();
    assert!(matches!(
        settlement(&library).settle(approval(&plan), NOW + 4).await,
        Err(RecoverOwnedAudioError::NotStaged { ordinal: 0 })
    ));
    AudioRestorationService::new(library.store.clone(), locking(&library))
        .reconcile_staged(approval(&plan), NOW + 5)
        .await
        .unwrap();
    assert!(matches!(
        settlement(&library).settle(approval(&plan), NOW + 6).await,
        Err(RecoverOwnedAudioError::NotStaged { ordinal: 1 })
    ));
}

#[tokio::test]
async fn stale_locators_and_new_dependencies_leave_intent_and_files_untouched() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    stage(&library, &plan).await;

    sqlx::query("UPDATE tracks SET data = json_set(data, '$.path', ?1) WHERE id = ?2")
        .bind(staging_path(&library, &plan, 0).to_str().unwrap())
        .bind(&seed.track)
        .execute(&library.pool)
        .await
        .unwrap();
    assert!(matches!(
        settlement(&library).settle(approval(&plan), NOW + 1).await,
        Err(RecoverOwnedAudioError::DependenciesChanged)
    ));
    sqlx::query("UPDATE tracks SET data = json_set(data, '$.path', ?1) WHERE id = ?2")
        .bind(seed.path.to_str().unwrap())
        .bind(&seed.track)
        .execute(&library.pool)
        .await
        .unwrap();

    let (adapter, entered, resume) = pause_adapter(&library, PausePoint::RecoveryPayload);
    let action = AudioLocatorSettlementService::new(library.store.clone(), adapter);
    let approved = approval(&plan);
    let worker = tokio::spawn(async move { action.settle(approved, NOW + 2).await });
    wait_entered(&entered).await;
    library.profile().await;
    library.enroll(&seed).await;
    resume.send(()).unwrap();
    assert!(matches!(
        worker.await.unwrap(),
        Err(RecoverOwnedAudioError::Inspection(
            InspectAudioRecoveryError::ChangedDuringInspection { .. }
        ))
    ));
    assert!(matches!(
        settlement(&library).settle(approval(&plan), NOW + 3).await,
        Err(RecoverOwnedAudioError::DependenciesChanged)
    ));
    assert!(staging_path(&library, &plan, 0).is_file());
    assert!(
        library
            .store
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .unwrap()
            .settled_at_ms
            .is_none()
    );
}

#[tokio::test]
async fn failure_after_first_locator_write_rolls_back_receipt_and_every_locator() {
    let library = Library::new().await;
    let seed = library.seed_sources(A, None, &TEXT, None, true).await;
    let plan = review(&library, &seed).await;
    stage(&library, &plan).await;
    let before = library
        .store
        .detail(&seed.id)
        .await
        .unwrap()
        .unwrap()
        .tracks;
    sqlx::raw_sql("CREATE TRIGGER fixture_fail_clear BEFORE UPDATE OF data ON tracks
        WHEN OLD.id IN (SELECT track_id FROM owned_audio_recovery_entries WHERE ordinal = 1) BEGIN SELECT RAISE(ABORT, 'fixture fault'); END")
        .execute(&library.pool).await.unwrap();
    assert!(matches!(
        settlement(&library).settle(approval(&plan), NOW + 1).await,
        Err(RecoverOwnedAudioError::Persistence(_))
    ));
    let read = SqliteStore::new(open_read_only(&library.database).await.unwrap());
    assert_eq!(read.detail(&seed.id).await.unwrap().unwrap().tracks, before);
    assert!(
        read.audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .unwrap()
            .settled_at_ms
            .is_none()
    );
    sqlx::raw_sql("DROP TRIGGER fixture_fail_clear")
        .execute(&library.pool)
        .await
        .unwrap();
    assert_eq!(
        settlement(&library)
            .settle(approval(&plan), NOW + 2)
            .await
            .unwrap()
            .track_count,
        2
    );
}

#[tokio::test]
async fn conflict_at_writer_recheck_rolls_back_and_competing_restore_cannot_enter() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    stage(&library, &plan).await;
    let (adapter, entered, resume) = pause_adapter(&library, PausePoint::VerifyStaging);
    let action = AudioLocatorSettlementService::new(library.store.clone(), adapter);
    let approved = approval(&plan);
    let worker = tokio::spawn(async move { action.settle(approved, NOW + 1).await });
    wait_entered(&entered).await;
    assert!(matches!(
        AudioRestorationService::new(library.store.clone(), locking(&library))
            .restore(approval(&plan), NOW + 2)
            .await,
        Err(RecoverOwnedAudioError::Inspection(
            InspectAudioRecoveryError::Acquire(AcquireAudioRemovalLocksError::Busy(_))
        ))
    ));
    fs::write(&seed.path, b"unrelated disposable original").unwrap();
    resume.send(()).unwrap();
    assert!(matches!(
        worker.await.unwrap(),
        Err(RecoverOwnedAudioError::Files(_))
    ));
    assert_eq!(
        fs::read(&seed.path).unwrap(),
        b"unrelated disposable original"
    );
    assert!(staging_path(&library, &plan, 0).is_file());
    assert!(matches!(
        settlement(&library).settle(approval(&plan), NOW + 3).await,
        Err(RecoverOwnedAudioError::UnsafeTrack {
            location: AudioRecoveryLocation::Conflict,
            ..
        })
    ));
    assert!(
        library
            .store
            .audio_removal_journal(&plan.evidence.id)
            .await
            .unwrap()
            .unwrap()
            .settled_at_ms
            .is_none()
    );
}
