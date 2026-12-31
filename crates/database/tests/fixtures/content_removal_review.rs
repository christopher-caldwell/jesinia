use super::{
    capture_source_inventory::captured_sidecars,
    exact_owned_files::{Change, Interleave, adapter, gate},
    locked_audio_review::{approval, review},
    owned_audio_settlement::{locking, stage},
    processing_artifact_inventory::{PARAKEET, WHISPER, add_run, checkpoint, id, work},
    recovery_artifact_inventory::{review_id, save_cleanup, scratch},
    *,
};
use jesinia_application::{
    cleanup::CleanupState,
    storage::content::{
        exact_files::ExactOwnedFileInspection,
        exact_review::{
            ContentBindingIssue, ContentReviewFreshness, ContentTreatment, ExactContentReviewStore,
        },
        inventory::{
            ContentInventoryScope, InventoryDependency, InventorySource, SharedContentToPreserve,
        },
        removal::{
            AudioRemovalRevalidationStore, AudioRestorationService, OwnedAudioScopeInspection,
        },
        removal_review::*,
    },
};
use std::time::Instant;

async fn planner(
    library: &Library,
    native: impl ExactOwnedFileInspection + 'static,
    recording_id: &str,
    scope: ContentInventoryScope,
) -> (ContentRemovalReviewPlanner, ReviewContentRemovalInput) {
    let physical = LocalStorageInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    }
    .owned_audio_scope()
    .await
    .unwrap();
    let store = SqliteStore::new(open_read_only(&library.database).await.unwrap());
    (
        ContentRemovalReviewPlanner::new(Arc::new(store), Arc::new(native)),
        ReviewContentRemovalInput {
            recording_id: recording_id.into(),
            scope,
            library: physical,
        },
    )
}

async fn ready(
    library: &Library,
    recording: &str,
    scope: ContentInventoryScope,
) -> (ContentRemovalReviewReport, [u8; 32], serde_json::Value) {
    let (planner, input) = planner(library, adapter(library), recording, scope).await;
    let outcome = planner
        .with_review(input, |held| {
            Box::pin(async move {
                assert!(held.scope_is_held().await.unwrap());
                let manifest = held.manifest();
                (
                    *manifest.digest(),
                    serde_json::from_slice(manifest.payload()).unwrap(),
                )
            })
        })
        .await
        .unwrap();
    match outcome {
        ContentRemovalReviewOutcome::Reviewed {
            report,
            continuation: (digest, manifest),
        } => (report, digest, manifest),
        ContentRemovalReviewOutcome::Blocked(report) => panic!("blocked: {:?}", report.blockers),
    }
}

async fn blocked(
    library: &Library,
    native: impl ExactOwnedFileInspection + 'static,
    recording: &str,
    scope: ContentInventoryScope,
) -> ContentRemovalReviewReport {
    let (planner, input) = planner(library, native, recording, scope).await;
    let outcome: ContentRemovalReviewOutcome<()> = planner
        .with_review(input, |_| {
            Box::pin(async { panic!("blocked review reached continuation") })
        })
        .await
        .unwrap();
    let ContentRemovalReviewOutcome::Blocked(report) = outcome else {
        panic!("expected blocked review");
    };
    assert!(report.manifest.is_none());
    assert!(!report.blockers.is_empty());
    report
}

#[tokio::test]
async fn native_whole_and_transcript_reviews_bind_distinct_exact_manifests() {
    use ContentInventoryScope::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    library
        .store
        .rename(&seed.id, "private user title")
        .await
        .unwrap();
    sqlx::query(
        "UPDATE recordings SET generated_title='private generated title',
        source_title='fixture-private-title',
        metadata=json_set(metadata,'$.manifest',json(?2)) WHERE id=?1",
    )
    .bind(&seed.id)
    .bind(fs::read_to_string(seed.path.with_file_name("manifest.json")).unwrap())
    .execute(&library.pool)
    .await
    .unwrap();
    library
        .store
        .correct(
            &Correction {
                id: "private-correction".into(),
                segment_id: format!("{}-0", seed.run),
                replacement_text: Some("private corrected text".into()),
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

    let (transcript, digest, manifest) = ready(&library, &seed.id, TranscriptOnly).await;
    let summary = transcript.manifest.as_ref().unwrap();
    assert_eq!(summary.proposed_files, 6);
    assert_eq!(summary.preserved_owned_files, 1);
    assert_eq!(
        transcript.database.treatment.user_title,
        ContentTreatment::Preserve
    );
    assert_eq!(
        transcript.database.treatment.source_title,
        ContentTreatment::Preserve
    );
    assert_eq!(
        transcript.database.treatment.generated_title,
        ContentTreatment::ReviewForRemoval
    );
    assert_eq!(transcript.database.transcript.corrections, 1);
    assert_eq!(manifest["stamp"]["recording_id"], seed.id);
    assert_eq!(
        manifest["library"]["canonical_root"],
        library.root.to_str().unwrap()
    );
    let path = format!("captures/{A}/microphone-raw.caf");
    let audio = &manifest["names"][&path];
    assert_eq!(audio["preserved"], true);
    assert_eq!(audio["evidence"]["state"], "verified");
    assert_eq!(
        audio["evidence"]["file"]["inode"],
        fs::metadata(&seed.path).unwrap().ino()
    );
    assert_eq!(audio["evidence"]["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(
        manifest["names"][format!("captures/{A}/system-raw.caf")]["evidence"]["state"],
        "absent"
    );
    let encoded = serde_json::to_string(&transcript).unwrap();
    for private in [
        &seed.id,
        A,
        "private user title",
        "private corrected text",
        "private generated title",
        "canonical_root",
        "microphone-raw",
        "sha256",
        "file_and_alias_binding",
    ] {
        assert!(!encoded.contains(private), "report exposed {private}");
    }

    let (whole, whole_digest, manifest) = ready(&library, &seed.id, WholeRecording).await;
    assert_ne!(digest, whole_digest);
    assert_eq!(manifest["names"][path]["preserved"], false);
    assert_eq!(whole.manifest.unwrap().proposed_files, 7);
    assert_eq!(
        whole.database.operation,
        ContentDatabaseRemoval::RemoveRecordingAndLocalCopies
    );
    let (_, reopened_digest, _) = ready(&library, &seed.id, TranscriptOnly).await;
    assert_eq!(digest, reopened_digest);
    let (planner, input) = planner(&library, adapter(&library), &seed.id, TranscriptOnly).await;
    let writer = library.store.clone();
    let checked = planner
        .with_review(input, move |held| {
            Box::pin(async move {
                let mut unit = writer.begin_audio_removal_revalidation().await.unwrap();
                let fresh = writer
                    .revalidate_content_review(&mut unit, held.manifest().database_stamp())
                    .await
                    .unwrap();
                assert!(matches!(fresh, ContentReviewFreshness::Unchanged(_)));
                assert!(held.scope_is_held().await.unwrap());
                // Exercise the checked boundary without writing or committing.
                drop(unit);
                *held.manifest().digest()
            })
        })
        .await
        .unwrap();
    assert!(
        matches!(checked, ContentRemovalReviewOutcome::Reviewed { continuation, .. } if continuation == digest)
    );
    sqlx::query("UPDATE recordings SET source_title='unproven transcript fallback' WHERE id=?1")
        .bind(&seed.id)
        .execute(&library.pool)
        .await
        .unwrap();
    let (fallback, fallback_digest, _) = ready(&library, &seed.id, TranscriptOnly).await;
    assert_eq!(
        fallback.database.treatment.source_title,
        ContentTreatment::ReplaceWithNeutralTitle
    );
    assert_eq!(
        fallback.database.treatment.user_title,
        ContentTreatment::Preserve
    );
    assert_ne!(fallback_digest, digest);
    assert!(seed.path.is_file());
}

#[tokio::test]
async fn imported_transcript_and_managed_media_have_distinct_preservation_rules() {
    use ContentInventoryScope::*;
    let library = Library::new().await;
    gate(&library).await;
    let external = tempfile::tempdir().unwrap();
    let original = external.path().join("read-only-original.caf");
    fs::write(&original, b"synthetic external audio").unwrap();
    let source_key = "macparakeet:synthetic";
    let recording = jesinia_domain::stable_id("recording", source_key);
    let mut track =
        fixture_audio_track(&recording, "external-track", TrackKind::File, &original).await;
    track.provenance["ownership"] = json!("external_read_only");
    library
        .store
        .import(&ImportBundle {
            recording: Recording {
                id: recording.clone(),
                source_key: source_key.into(),
                source_kind: "meeting".into(),
                source_title: "ambiguous imported title".into(),
                title_override: None,
                generated_title: None,
                created_at: THEN.into(),
                duration_ms: Some(1000),
                metadata: json!({"origin":"macparakeet_database_read_only"}),
            },
            tracks: vec![track],
            segments: vec![TranscriptSegment {
                id: "imported-fixture-segment".into(),
                recording_id: recording.clone(),
                run_id: format!("import:{recording}"),
                track_id: None,
                ordinal: 0,
                start_ms: None,
                end_ms: None,
                text: "private imported text".into(),
                speaker_claim: None,
                evidence: json!({}),
            }],
            original: json!({"cleanTranscript":"private imported text"}),
            warnings: vec![],
        })
        .await
        .unwrap();
    for scope in [TranscriptOnly, WholeRecording] {
        let (report, _, private) = ready(&library, &recording, scope).await;
        assert_eq!(report.database.source, InventorySource::LegacyCatalog);
        assert!(report.database.recognized_import_transcript);
        assert_eq!(report.database.transcript.imported_segments, 1);
        assert_eq!(report.database.external_locators, 1);
        assert_eq!(
            report.database.treatment.source_locators,
            if scope == TranscriptOnly {
                ContentTreatment::Preserve
            } else {
                ContentTreatment::ReviewForRemoval
            }
        );
        assert!(
            report
                .preserve_shared
                .contains(&SharedContentToPreserve::ExternalOriginals)
        );
        assert!(private["names"].as_object().unwrap().is_empty());
        assert_eq!(
            report.database.treatment.source_title,
            if scope == TranscriptOnly {
                ContentTreatment::ReplaceWithNeutralTitle
            } else {
                ContentTreatment::ReviewForRemoval
            }
        );
    }
    assert_eq!(fs::read(&original).unwrap(), b"synthetic external audio");

    let source_key = "youtube:synthetic_planning";
    let recording = jesinia_domain::stable_id("recording", source_key);
    let path = library.root.join("media/synthetic_planning/source.m4a");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"synthetic managed audio").unwrap();
    let metadata = json!({"id":"synthetic_planning","title":"private source metadata"});
    fs::write(
        path.with_file_name("metadata.json"),
        serde_json::to_vec_pretty(&metadata).unwrap(),
    )
    .unwrap();
    let track = fixture_audio_track(&recording, "managed-track", TrackKind::File, &path).await;
    library
        .store
        .import(&ImportBundle {
            recording: Recording {
                id: recording.clone(),
                source_key: source_key.into(),
                source_kind: "youtube".into(),
                source_title: "private source metadata".into(),
                title_override: None,
                generated_title: None,
                created_at: THEN.into(),
                duration_ms: Some(1000),
                metadata: metadata.clone(),
            },
            tracks: vec![track],
            segments: vec![],
            original: metadata,
            warnings: vec![],
        })
        .await
        .unwrap();
    let (transcript, _, manifest) = ready(&library, &recording, TranscriptOnly).await;
    assert_eq!(
        transcript.database.treatment.source_title,
        ContentTreatment::Preserve
    );
    assert_eq!(transcript.manifest.unwrap().preserved_owned_files, 2);
    assert_eq!(
        manifest["names"]["media/synthetic_planning/metadata.json"]["preserved"],
        true
    );
    let (whole, _, _) = ready(&library, &recording, WholeRecording).await;
    assert_eq!(whole.manifest.unwrap().proposed_files, 2);
    assert!(path.is_file());
}

#[tokio::test]
async fn missing_ownership_protection_enrollment_and_mixed_ledgers_block_planning() {
    use ContentInventoryScope::WholeRecording;
    use ContentRemovalReviewBlocker::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    let report = blocked(&library, adapter(&library), &seed.id, WholeRecording).await;
    assert_eq!(report.blockers, [OwnershipUncertain]);
    assert!(!library.root.join("fixture.db.storage-access.lock").exists());

    gate(&library).await;
    library.profile().await;
    library.enroll(&seed).await;
    sqlx::query("INSERT INTO content_protection VALUES (?1,1)")
        .bind(&seed.id)
        .execute(&library.pool)
        .await
        .unwrap();
    let report = blocked(&library, adapter(&library), &seed.id, WholeRecording).await;
    assert!(
        report
            .blockers
            .contains(&Dependency(InventoryDependency::RecordingProtection))
    );
    assert!(
        report
            .blockers
            .contains(&Dependency(InventoryDependency::LinkedEnrollment))
    );
    assert_eq!(
        report.database.treatment.linked_enrollment,
        ContentTreatment::Preserve
    );

    fs::rename(&other.path, library.root.join("parked-synthetic-source")).unwrap();
    let missing = blocked(&library, adapter(&library), &other.id, WholeRecording).await;
    assert!(
        missing
            .blockers
            .iter()
            .any(|blocker| matches!(blocker, SourceCoverage(_)))
    );
    save_cleanup(
        &library,
        review_id(90),
        vec![
            scratch(&library, &seed.run, "request.json"),
            scratch(&library, &other.run, "request.json"),
        ],
        CleanupState::Reviewed,
    )
    .await;
    let report = blocked(&library, adapter(&library), &other.id, WholeRecording).await;
    assert!(
        report
            .blockers
            .contains(&DatabaseBinding(ContentBindingIssue::MixedScratchReview))
    );
}

#[tokio::test]
async fn live_audio_blocks_while_restored_history_is_an_explicit_retirement_obligation() {
    use ContentInventoryScope::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    let plan = review(&library, &seed).await;
    stage(&library, &plan).await;
    for scope in [TranscriptOnly, WholeRecording] {
        let blocked = blocked(&library, adapter(&library), &seed.id, scope).await;
        assert!(
            blocked
                .blockers
                .contains(&ContentRemovalReviewBlocker::Dependency(
                    InventoryDependency::LiveAudioJournal
                ))
        );
    }
    AudioRestorationService::new(library.store.clone(), locking(&library))
        .restore(approval(&plan), NOW + 1)
        .await
        .unwrap();
    let (transcript, _, _) = ready(&library, &seed.id, TranscriptOnly).await;
    assert_eq!(transcript.database.retire_terminal_audio_intents, 0);
    assert_eq!(
        transcript.database.treatment.terminal_audio_journals,
        ContentTreatment::PreserveHistoricalEvidence
    );
    let (whole, _, manifest) = ready(&library, &seed.id, WholeRecording).await;
    assert_eq!(whole.database.retire_terminal_audio_intents, 1);
    assert_eq!(
        whole.database.treatment.terminal_audio_journals,
        ContentTreatment::ReviewTerminalRetirement
    );
    assert_eq!(whole.manifest.unwrap().proposed_files, 7);
    let source_claims = &manifest["names"][format!("captures/{A}/microphone-raw.caf")]["claims"];
    assert_eq!(source_claims.as_array().unwrap().len(), 2);
    assert!(
        source_claims
            .as_array()
            .unwrap()
            .iter()
            .any(|claim| claim["ledger_id"] == plan.evidence.id)
    );
    assert!(seed.path.is_file());
}

#[tokio::test]
async fn stale_database_file_replacement_and_late_alias_never_admit_provisional_names() {
    use ContentInventoryScope::TranscriptOnly;
    use ContentRemovalReviewBlocker::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let sidecar = seed.path.with_file_name("transcript.json");
    let report = blocked(
        &library,
        Interleave {
            native: Arc::new(adapter(&library)),
            change: Change::Database(library.pool.clone(), seed.id.clone()),
        },
        &seed.id,
        TranscriptOnly,
    )
    .await;
    assert_eq!(report.blockers, [StaleDatabase]);
    let report = blocked(
        &library,
        Interleave {
            native: Arc::new(adapter(&library)),
            change: Change::File(sidecar.clone()),
        },
        &seed.id,
        TranscriptOnly,
    )
    .await;
    assert!(report.blockers.contains(&ChangedFilesOrReferences));
    captured_sidecars(&library, &seed, A);
    let report = blocked(
        &library,
        Interleave {
            native: Arc::new(adapter(&library)),
            change: Change::LateReference {
                pool: library.pool.clone(),
                track: other.track.clone(),
                path: sidecar,
            },
        },
        &seed.id,
        TranscriptOnly,
    )
    .await;
    assert_eq!(report.blockers, [StaleDatabase]);
    let report = blocked(&library, adapter(&library), &seed.id, TranscriptOnly).await;
    assert!(report.blockers.contains(&AliasedFiles));
}

#[tokio::test]
async fn long_review_keeps_guards_after_caller_cancellation() {
    let library = Library::new().await;
    let text = vec!["synthetic segment"; 1602];
    let seed = library.seed(A, None, &text).await;
    captured_sidecars(&library, &seed, A);
    let gate = gate(&library).await;
    for ordinal in 0..132 {
        add_run(&library, &seed, &id(ordinal), WHISPER, "interrupted").await;
    }
    let run = id(133);
    add_run(&library, &seed, &run, PARAKEET, "failed").await;
    let folder = work(&library, &run).join("parakeet-chunks");
    fs::create_dir_all(&folder).unwrap();
    for ordinal in 0..120 {
        checkpoint(&folder, &seed, &run, PARAKEET, ordinal);
    }
    let (report, _, manifest) = {
        let start = Instant::now();
        let result = ready(&library, &seed.id, ContentInventoryScope::TranscriptOnly).await;
        eprintln!(
            "long combined review: {} ms, {} manifest bytes",
            start.elapsed().as_millis(),
            serde_json::to_vec(&result.2).unwrap().len()
        );
        result
    };
    assert_eq!(report.database.transcript.segments, 1602);
    assert_eq!(report.database.runs.runs, 134);
    assert_eq!(report.manifest.unwrap().proposed_files, 126);
    assert!(
        manifest["names"][format!("models/work/{run}/parakeet-chunks/chunk-0119.json")].is_object()
    );

    let (planner, input) = planner(
        &library,
        adapter(&library),
        &seed.id,
        ContentInventoryScope::TranscriptOnly,
    )
    .await;
    let (started, entered) = tokio::sync::oneshot::channel();
    let (resume, release) = tokio::sync::oneshot::channel();
    let (done, finished) = tokio::sync::oneshot::channel();
    let caller = tokio::spawn(async move {
        planner
            .with_review(input, move |held| {
                Box::pin(async move {
                    started.send(()).unwrap();
                    release.await.unwrap();
                    done.send(held.scope_is_held().await.unwrap()).unwrap();
                })
            })
            .await
    });
    entered.await.unwrap();
    caller.abort();
    assert!(gate.acquire(false).await.is_err());
    resume.send(()).unwrap();
    assert!(finished.await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if gate.acquire(false).await.is_ok() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
