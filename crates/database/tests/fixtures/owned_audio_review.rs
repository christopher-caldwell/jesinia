use super::*;
use parakeet_application::{LibraryQueries, storage::content::removal::*};

fn service(
    library: &Library,
    store: Arc<SqliteStore>,
    activity: Arc<dyn ContentActivityInspection>,
) -> AudioRemovalReviewService {
    let filesystem = Arc::new(LocalStorageInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    });
    AudioRemovalReviewService::new(
        store.clone(),
        ContentAudioService::new(store.clone(), filesystem.clone()),
        store.clone(),
        activity,
        filesystem,
        store.clone(),
        store,
    )
}

pub(super) fn review_service(library: &Library) -> AudioRemovalReviewService {
    service(library, library.store.clone(), Arc::new(library.activity()))
}

#[track_caller]
pub(super) fn ready(review: ReviewOwnedAudioOutcome) -> AudioRemovalPlan {
    match review {
        ReviewOwnedAudioOutcome::Reviewed(plan) => plan,
        ReviewOwnedAudioOutcome::Blocked(report) => panic!("review was blocked: {report:?}"),
    }
}

#[track_caller]
fn blocked(review: ReviewOwnedAudioOutcome) -> BlockedAudioRemoval {
    match review {
        ReviewOwnedAudioOutcome::Blocked(report) => report,
        ReviewOwnedAudioOutcome::Reviewed(_) => panic!("review unexpectedly succeeded"),
    }
}

fn held(report: &BlockedAudioRemoval, blocker: ContentPreviewBlocker) -> bool {
    report
        .blockers
        .contains(&OwnedAudioBlocker::Content { blocker })
}

#[tokio::test]
async fn manual_review_at_keep_is_durable_exact_and_cancelable() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let original = serde_json::to_value(library.store.detail(&seed.id).await.unwrap()).unwrap();
    let audio = fs::read(&seed.path).unwrap();
    let plan = ready(
        review_service(&library)
            .review(&seed.id, NOW)
            .await
            .unwrap(),
    );
    let evidence = &plan.evidence;
    assert_eq!(
        evidence.intent,
        AudioRemovalIntent::ManualRemoveRecordingAudio
    );
    assert_eq!(evidence.recording_id, seed.id);
    assert_eq!(
        evidence.scope.canonical_root,
        library.root.to_str().unwrap()
    );
    assert_eq!(
        evidence.scope.canonical_database,
        library.database.to_str().unwrap()
    );
    assert_eq!(evidence.processing_run_ids, [seed.run]);
    assert_eq!(evidence.tracks.len(), 1);
    let track = &evidence.tracks[0];
    assert_eq!(track.track_id, seed.track);
    assert_eq!(track.saved_path, seed.path.to_str().unwrap());
    let fingerprint = LocalAudioIdentity.identify(&seed.path).await.unwrap();
    assert_eq!(track.sha256, fingerprint.sha256);
    let metadata = fs::metadata(&seed.path).unwrap();
    assert_eq!(track.identity.inode, metadata.ino());
    assert_eq!(track.logical_bytes, metadata.len());
    assert_eq!(track.allocated_bytes, metadata.blocks() * 512);
    assert_eq!(evidence.computed_digest().unwrap(), plan.digest);

    let reopened = Arc::new(SqliteStore::new(
        open_read_only(&library.database).await.unwrap(),
    ));
    let readonly = service(&library, reopened, Arc::new(library.activity()));
    assert_eq!(readonly.show(&evidence.id).await.unwrap(), plan);
    assert!(matches!(
        readonly.check(&evidence.id).await.unwrap(),
        AudioRemovalFreshness::MatchesObservation
    ));
    assert!(matches!(
        readonly.show("bad-id").await,
        Err(ReadAudioRemovalPlanError::Invalid(_))
    ));
    assert!(matches!(
        readonly.show(&uuid::Uuid::new_v4().to_string()).await,
        Err(ReadAudioRemovalPlanError::NotFound)
    ));

    let writer = review_service(&library);
    let second = ready(writer.review(&seed.id, NOW).await.unwrap());
    assert_ne!(second.evidence.id, evidence.id);
    let (first_cancel, second_cancel) = tokio::join!(
        writer.cancel(&evidence.id, NOW + 1),
        writer.cancel(&evidence.id, NOW + 2),
    );
    let cancelled = first_cancel.unwrap();
    assert_eq!(cancelled, second_cancel.unwrap());
    assert_eq!(cancelled.evidence, *evidence);
    assert_eq!(cancelled.digest, plan.digest);
    assert!(
        matches!(cancelled.state, AudioRemovalPlanState::Cancelled { at_ms } if [NOW + 1, NOW + 2].contains(&at_ms))
    );
    assert_eq!(
        writer.cancel(&evidence.id, NOW + 2).await.unwrap(),
        cancelled
    );
    assert_eq!(readonly.show(&evidence.id).await.unwrap(), cancelled);
    assert!(matches!(
        readonly.check(&evidence.id).await.unwrap(),
        AudioRemovalFreshness::Cancelled
    ));
    assert_eq!(fs::read(&seed.path).unwrap(), audio);
    assert_eq!(
        serde_json::to_value(library.store.detail(&seed.id).await.unwrap()).unwrap(),
        original
    );
    assert!(!library.root.join(".cleanup").exists());

    // A corrupted review receipt must never be presented as verified evidence.
    sqlx::query(
        "UPDATE owned_audio_removal_plans SET digest = substr(digest, 2) || 'x' WHERE id = ?",
    )
    .bind(&second.evidence.id)
    .execute(&library.pool)
    .await
    .unwrap();
    assert!(matches!(
        readonly.show(&second.evidence.id).await,
        Err(ReadAudioRemovalPlanError::Persistence(_))
    ));
}

#[tokio::test]
async fn changed_policy_evidence_file_and_root_are_distinct_checks() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let writer = review_service(&library);
    let plan = ready(writer.review(&seed.id, NOW).await.unwrap());
    let id = &plan.evidence.id;
    let other_root = tempfile::tempdir().unwrap();
    let other_service = AudioRemovalReviewService::new(
        library.store.clone(),
        ContentAudioService::new(library.store.clone(), library.counting_audio()),
        library.store.clone(),
        Arc::new(library.activity()),
        Arc::new(LocalStorageInspection {
            root: other_root.path().into(),
            database: library.database.clone(),
        }),
        library.store.clone(),
        library.store.clone(),
    );
    assert_eq!(other_service.show(id).await.unwrap(), plan);
    assert!(matches!(
        other_service.check(id).await.unwrap(),
        AudioRemovalFreshness::ScopeChanged
    ));

    // Match the saved content hash and mtime on a different physical file.
    let bytes = fs::read(&seed.path).unwrap();
    let modified = fs::metadata(&seed.path).unwrap().modified().unwrap();
    let replacement = seed.path.with_extension("replacement");
    fs::write(&replacement, &bytes).unwrap();
    fs::File::open(&replacement)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::rename(&replacement, &seed.path).unwrap();
    assert!(matches!(
        writer.check(id).await.unwrap(),
        AudioRemovalFreshness::ChangedTargets
    ));
    let replacement_plan = ready(writer.review(&seed.id, NOW).await.unwrap());
    let replacement_id = &replacement_plan.evidence.id;

    let settings = ContentRetentionService::new(library.store.clone(), library.store.clone());
    settings
        .save_policy(SaveContentRetentionPolicyInput {
            policy: ContentRetentionPolicy::default(),
            expected_revision: 0,
        })
        .await
        .unwrap();
    let AudioRemovalFreshness::StaleRevision { expected, actual } =
        writer.check(replacement_id).await.unwrap()
    else {
        panic!()
    };
    assert_ne!(expected.policy, actual.policy);
    assert_eq!(expected.evidence, actual.evidence);
    let new = ready(writer.review(&seed.id, NOW).await.unwrap());
    library.profile().await;
    library.enroll(&seed).await;
    let AudioRemovalFreshness::StaleRevision { expected, actual } =
        writer.check(&new.evidence.id).await.unwrap()
    else {
        panic!()
    };
    assert_eq!(expected.policy, actual.policy);
    assert_ne!(expected.evidence, actual.evidence);
}

#[tokio::test]
async fn exclusions_block_the_entire_recording_and_never_persist_a_partial_plan() {
    use ContentPreviewBlocker::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let source = fs::read(&seed.path).unwrap();
    let original = tempfile::NamedTempFile::new().unwrap();
    fs::write(original.path(), b"External original").unwrap();
    let writer = review_service(&library);

    // A saved playback track is part of the audio action, although Current
    // transcription coverage depends only on the original source tracks.
    let external = AudioTrack {
        id: "external-playback".into(),
        recording_id: seed.id.clone(),
        kind: TrackKind::Playback,
        path: original.path().to_str().unwrap().into(),
        available: true,
        start_offset_ms: Some(0),
        sample_rate: None,
        duration_ms: None,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: json!({"ownership":"external_read_only"}),
    };
    sqlx::query("INSERT INTO tracks (id, recording_id, data) VALUES (?, ?, ?)")
        .bind(&external.id)
        .bind(&seed.id)
        .bind(serde_json::to_string(&external).unwrap())
        .execute(&library.pool)
        .await
        .unwrap();
    let report = blocked(writer.review(&seed.id, NOW).await.unwrap());
    assert_eq!(report.tracks.len(), 2);
    let excluded = report
        .tracks
        .iter()
        .find(|track| track.reference.track_id == external.id)
        .unwrap();
    assert_eq!(
        excluded.reference.path.as_deref(),
        Some(external.path.as_str())
    );
    assert!(excluded.blockers.contains(&ExternalAudio));
    assert!(
        report
            .tracks
            .iter()
            .any(|track| track.reference.track_id == seed.track
                && matches!(
                    track.observation,
                    Some(AudioTrackObservation::Present {
                        ownership: AudioOwnership::VerifiedAppOwned,
                        ..
                    })
                ))
    );
    sqlx::query("DELETE FROM tracks WHERE id = ?")
        .bind(&external.id)
        .execute(&library.pool)
        .await
        .unwrap();

    let alias = library.seed(B, Some(&seed.path), &TEXT).await;
    let report = blocked(writer.review(&seed.id, NOW).await.unwrap());
    assert!(report.tracks[0].blockers.contains(&SharedAudio));
    let report = blocked(writer.review(&alias.id, NOW).await.unwrap());
    assert!(matches!(
        report.tracks[0].observation,
        Some(AudioTrackObservation::Present {
            ownership: AudioOwnership::Uncertain {
                reason: AudioInspectionIssue::AliasLocator
            },
            ..
        })
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM owned_audio_removal_plans")
            .fetch_one(&library.pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(fs::read(&seed.path).unwrap(), source);
    assert_eq!(fs::read(original.path()).unwrap(), b"External original");
}

#[tokio::test]
async fn manual_review_respects_protection_work_and_live_dependencies() {
    use ContentPreviewBlocker::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let writer = review_service(&library);
    let playback_root = library.root.join("playback");
    fs::create_dir(&playback_root).unwrap();
    let playback = fs::File::create(playback_root.join(".source-use.lock")).unwrap();
    playback.lock_shared().unwrap();
    assert!(held(
        &blocked(writer.review(&seed.id, NOW).await.unwrap()),
        ActivePlayback
    ));
    drop(playback);

    let owner = FileProcessingOwnership::for_database(&library.database).unwrap();
    let lease = owner.try_acquire(&seed.run).await.unwrap().unwrap();
    assert!(held(
        &blocked(writer.review(&seed.id, NOW).await.unwrap()),
        ActiveProcessing
    ));
    drop(lease);

    let settings = ContentRetentionService::new(library.store.clone(), library.store.clone());
    settings
        .set_protection(SetContentProtectionInput {
            recording_id: seed.id.clone(),
            keep_indefinitely: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    let report = blocked(writer.review(&seed.id, NOW).await.unwrap());
    assert!(
        report
            .blockers
            .contains(&OwnedAudioBlocker::RecordingProtected)
    );
    assert_eq!(report.tracks[0].reference.track_id, seed.track);
    assert!(report.tracks[0].observation.is_none());
    settings
        .set_protection(SetContentProtectionInput {
            recording_id: seed.id.clone(),
            keep_indefinitely: false,
            expected_revision: 1,
        })
        .await
        .unwrap();

    library.profile().await;
    library.enroll(&seed).await;
    let report = blocked(writer.review(&seed.id, NOW).await.unwrap());
    assert!(held(&report, ConfirmedEnrollment));
    assert!(report.tracks[0].observation.is_none());
    assert!(seed.path.is_file());

    let preview_seed = library.seed(B, None, &TEXT).await;
    library
        .store
        .create_transcript_candidate(&CreateTranscriptCandidate {
            recording_id: preview_seed.id.clone(),
            expected_revision: 1,
            track_ids: vec![preview_seed.track.clone()],
            model: "fixture".into(),
            model_revision: "1".into(),
        })
        .await
        .unwrap();
    let report = blocked(writer.review(&preview_seed.id, NOW).await.unwrap());
    assert_eq!(report.work, ContentWorkEvidence::PendingPreview);
    assert!(report.blockers.contains(&OwnedAudioBlocker::UnverifiedWork));
    assert!(matches!(
        writer.review("missing-recording", NOW).await,
        Err(ReviewOwnedAudioError::NotFound)
    ));
}

#[tokio::test]
async fn explicit_review_streams_a_file_beyond_the_normal_preview_budget() {
    let library = Library::new().await;
    let length = MAX_AUDIO_HASH_BYTES + 1;
    let seed = library.seed_audio(A, None, &TEXT, Some(length)).await;
    let facts = ContentFactsService::new(library.store.clone())
        .page(input())
        .await
        .unwrap();
    let preview_audio = ContentAudioService::new(library.store.clone(), library.counting_audio());
    let preview = preview_audio.page(&facts).await.unwrap();
    assert!(matches!(
        preview.inspection.tracks[0].observation,
        AudioTrackObservation::Present {
            ownership: AudioOwnership::Uncertain {
                reason: AudioInspectionIssue::HashBudget
            },
            ..
        }
    ));
    assert!(preview.exclusive_owned_file(&seed.track).is_none());
    let plan = ready(
        review_service(&library)
            .review(&seed.id, NOW)
            .await
            .unwrap(),
    );
    let track = &plan.evidence.tracks[0];
    assert_eq!(track.logical_bytes, length);
    assert!(track.allocated_bytes < length);
    assert_eq!(
        track.sha256,
        LocalAudioIdentity
            .identify(&seed.path)
            .await
            .unwrap()
            .sha256
    );
}

struct ChangeBeforeInsert(Arc<SqliteStore>);

#[async_trait::async_trait]
impl AudioRemovalPlanWrites for ChangeBeforeInsert {
    async fn insert_audio_removal_plan(
        &self,
        plan: &AudioRemovalPlan,
    ) -> Result<InsertAudioRemovalPlan, parakeet_application::PersistenceError> {
        let settings = ContentRetentionService::new(self.0.clone(), self.0.clone());
        settings
            .save_policy(SaveContentRetentionPolicyInput {
                policy: ContentRetentionPolicy::default(),
                expected_revision: plan.evidence.revision.policy,
            })
            .await
            .unwrap();
        self.0.insert_audio_removal_plan(plan).await
    }

    async fn cancel_audio_removal_plan(
        &self,
        id: &str,
        at_ms: i64,
    ) -> Result<Option<AudioRemovalPlan>, parakeet_application::PersistenceError> {
        self.0.cancel_audio_removal_plan(id, at_ms).await
    }
}

#[tokio::test]
async fn revision_change_at_the_guarded_insert_rejects_the_review() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let filesystem = Arc::new(LocalStorageInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    });
    let service = AudioRemovalReviewService::new(
        library.store.clone(),
        ContentAudioService::new(library.store.clone(), filesystem.clone()),
        library.store.clone(),
        Arc::new(library.activity()),
        filesystem,
        library.store.clone(),
        Arc::new(ChangeBeforeInsert(library.store.clone())),
    );
    assert!(matches!(service.review(&seed.id, NOW).await,
        Err(ReviewOwnedAudioError::Stale { expected, actual }) if actual.policy == expected.policy + 1
    ));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM owned_audio_removal_plans")
            .fetch_one(&library.pool)
            .await
            .unwrap(),
        0
    );
    assert!(seed.path.is_file());
}
