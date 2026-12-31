use super::*;
use jesinia_application::{
    CapabilityError, LibraryService, MediaImport, MediaService, MediaTranscriptionService,
    TranscribeMediaInput, jobs::*, processing::*,
};
use jesinia_infrastructure::jobs::FileProcessingOwnership;
use std::sync::{Arc, Mutex};

fn sources(imported: bool) -> ImportBundle {
    let mut b = bundle();
    b.tracks[0].available = true;
    let mut mic = b.tracks[0].clone();
    mic.id = "mic".into();
    mic.kind = TrackKind::Microphone;
    b.tracks.push(mic);
    if imported {
        b.segments[0].track_id = Some("mic".into());
        let mut system = b.segments[0].clone();
        system.id = "imported-system".into();
        system.track_id = Some("track".into());
        system.text = "Existing system text".into();
        b.segments.push(system);
    } else {
        b.segments.clear();
    }
    b
}

fn service(
    tmp: &tempfile::TempDir,
    store: &Arc<SqliteStore>,
    engine: Arc<dyn SpeechProcessing>,
) -> Arc<ProcessingService> {
    controlled_service(tmp, store.clone(), engine, store.clone(), store.clone())
}

fn request() -> TranscribeRecordingInput {
    TranscribeRecordingInput {
        id: "r".into(),
        model: "selected-asr".into(),
    }
}

fn owner(run: &ProcessingRun) -> CandidateRunOwner {
    serde_json::from_value(run.configuration[TRANSCRIPT_CANDIDATE_KEY].clone()).unwrap()
}

#[tokio::test]
async fn whole_recording_retry_after_reopen_keeps_its_completed_peer_and_initializes_both_slots() {
    let (tmp, store) = database().await;
    store.import(&sources(false)).await.unwrap();
    let store = Arc::new(store);
    let engine = Arc::new(MeetingEngine {
        fail_once: Mutex::new(Some("track".into())),
        text: Some("candidate text"),
        ..Default::default()
    });
    let first = service(&tmp, &store, engine.clone());
    let error = first.recording(request()).await.unwrap_err();
    let retained = error.retained().unwrap();
    let completed = retained["completed_run_ids"][0].as_str().unwrap();
    let pending = store.transcript_candidate("r").await.unwrap().unwrap();
    assert_eq!(pending.state, CandidateState::Staging);
    assert!(pending.whole_recording);
    assert_eq!(pending.model, "whisper-base.en");
    assert_eq!(pending.model_revision, "test");
    assert_eq!(pending.sources.len(), 2);
    let failed = pending.sources[1].run_id.as_deref().unwrap();
    assert_eq!(pending.sources[1].status.as_deref(), Some("failed"));
    assert_eq!(pending.sources[0].run_id.as_deref(), Some(completed));
    assert!(
        store
            .detail("r")
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );
    assert!(
        store
            .original_transcript("r")
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_none()
    );
    drop(first);
    drop(store);

    let reopened = Arc::new(SqliteStore::new(
        open_existing(&tmp.path().join("test.db")).await.unwrap(),
    ));
    let processing = service(&tmp, &reopened, engine.clone());
    let retried = processing.retry(failed).await.unwrap();
    assert_eq!(owner(&retried).candidate_id, pending.id);
    assert_eq!(retried.configuration["retry_of_run_id"], failed);
    assert_eq!(*engine.calls.lock().unwrap(), ["mic", "track", "track"]);
    assert!(reopened.transcript_candidate("r").await.unwrap().is_none());
    let original = reopened.original_transcript("r").await.unwrap().unwrap();
    let current = reopened.detail("r").await.unwrap().unwrap().segments;
    assert_eq!(original.selection.revision, pending.base_revision + 1);
    let ids = |segments: &[TranscriptSegment]| {
        segments
            .iter()
            .map(|s| s.id.clone())
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(ids(&current), ids(&original.segments.unwrap()));
    assert!(current.iter().any(|s| s.run_id == completed));
    assert!(current.iter().any(|s| s.run_id == retried.id));
}

#[tokio::test]
async fn imported_retranscription_and_bounded_source_keep_title_corrections_search_and_export() {
    let (tmp, store) = database().await;
    store.import(&sources(true)).await.unwrap();
    store.rename("r", "Kept title").await.unwrap();
    store
        .correct(
            &Correction {
                id: "edit".into(),
                segment_id: "segment".into(),
                profile_id: None,
                replacement_text: Some("Kept correction".into()),
                action: "text".into(),
                created_at: "now".into(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    let store = Arc::new(store);
    let library = LibraryService::new(store.clone(), store.clone(), Arc::new(NoRecordingSource));
    let before = library.export_text("r").await.unwrap();
    let selection = store.transcript_selection("r").await.unwrap().unwrap();
    let engine = Arc::new(MeetingEngine {
        text: Some("unpublished text"),
        ..Default::default()
    });
    let processing = service(&tmp, &store, engine.clone());
    for (whole, start, duration, expected) in [
        (true, 0, None, CandidateState::Ready),
        (false, 0, None, CandidateState::Ineligible),
        (false, 3300, Some(540), CandidateState::Ineligible),
    ] {
        let runs = if whole {
            processing.recording(request()).await.unwrap()
        } else {
            vec![
                processing
                    .run(RunProcessingInput {
                        start_ms: start,
                        duration_ms: duration,
                        ..controlled_request()
                    })
                    .await
                    .unwrap(),
            ]
        };
        let candidate = store.transcript_candidate("r").await.unwrap().unwrap();
        assert_eq!(candidate.state, expected);
        for run in runs {
            let marker = owner(&run);
            assert_eq!(marker.candidate_id, candidate.id);
            assert_eq!(run.configuration["request"]["start_ms"], start);
            assert_eq!(run.configuration["request"]["duration_ms"], json!(duration));
            assert_eq!(
                store
                    .candidate_run_segments(&marker, &run.id)
                    .await
                    .unwrap()
                    .unwrap()[0]
                    .text,
                "unpublished text"
            );
        }
        assert_eq!(
            store.transcript_selection("r").await.unwrap().unwrap(),
            selection
        );
        assert_eq!(library.export_text("r").await.unwrap(), before);
        assert_eq!(
            library.show("r").await.unwrap().recording.title(),
            "Kept title"
        );
        assert_eq!(store.list(Some("Kept correction")).await.unwrap().len(), 1);
        assert!(
            store
                .list(Some("unpublished text"))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(discard_preview(&store, "r", &candidate.id).await);
    }
    assert!(before.contains("Kept correction"));
    assert!(before.contains("Existing system text"));
    assert_eq!(
        store
            .original_transcript("r")
            .await
            .unwrap()
            .unwrap()
            .segments
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn discarded_worker_cannot_publish_over_new_reservation_and_retains_lease_until_exit() {
    let (tmp, store) = database().await;
    let mut b = sources(false);
    b.tracks.pop();
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let other = Arc::new(SqliteStore::new(
        open_existing(&tmp.path().join("test.db")).await.unwrap(),
    ));
    let gate = Arc::new(GatedControlEngine::default());
    let processing = service(&tmp, &store, gate.clone());
    let work = processing.clone();
    let task = tokio::spawn(async move { work.run(controlled_request()).await });
    gate.started.notified().await;
    let run = other.pending_runs().await.unwrap().pop().unwrap();
    let marker = owner(&run);
    let empty = service(&tmp, &other, Arc::new(MeetingEngine::default()));
    assert!(matches!(
        empty.run(controlled_request()).await,
        Err(ProcessingError::Conflict(_))
    ));
    assert!(discard_preview(&other, "r", &marker.candidate_id).await);
    let locks = FileProcessingOwnership::for_database(&tmp.path().join("test.db")).unwrap();
    assert!(locks.try_acquire(&run.id).await.unwrap().is_none());
    let newer = empty.run(controlled_request()).await.unwrap();
    assert_ne!(owner(&newer).candidate_id, marker.candidate_id);
    assert!(processing.retry(&run.id).await.is_err());
    gate.release.notify_one();
    assert!(matches!(
        task.await.unwrap(),
        Err(ProcessingError::Conflict(_))
    ));
    assert!(locks.try_acquire(&run.id).await.unwrap().is_some());
    assert_eq!(
        other.run(&run.id).await.unwrap().unwrap().status,
        "interrupted"
    );
    let candidate = other.transcript_candidate("r").await.unwrap().unwrap();
    assert_eq!(candidate.id, owner(&newer).candidate_id);
    assert_eq!(candidate.state, CandidateState::Ineligible);
    assert!(
        other
            .detail("r")
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );
}

#[tokio::test]
async fn changed_selection_stages_late_output_and_invalid_preflight_leaves_slot_free() {
    let (tmp, store) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let gate = Arc::new(GatedControlEngine::default());
    let processing = service(&tmp, &store, gate.clone());
    let bad = RunProcessingInput {
        start_ms: 10_000,
        ..controlled_request()
    };
    assert!(matches!(
        processing.run(bad).await,
        Err(ProcessingError::Invalid(_))
    ));
    assert!(store.transcript_candidate("r").await.unwrap().is_none());
    assert!(store.pending_runs().await.unwrap().is_empty());
    let task = tokio::spawn(async move { processing.run(controlled_request()).await });
    gate.started.notified().await;
    store
        .correct(
            &Correction {
                id: "edit".into(),
                segment_id: "segment".into(),
                profile_id: None,
                replacement_text: Some("Edit made during inference".into()),
                action: "text".into(),
                created_at: "now".into(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    gate.release.notify_one();
    let run = task.await.unwrap().unwrap();
    let candidate = store.transcript_candidate("r").await.unwrap().unwrap();
    assert_eq!(candidate.state, CandidateState::Stale);
    assert_eq!(candidate.id, owner(&run).candidate_id);
    assert_eq!(
        store
            .candidate_run_segments(&owner(&run), &run.id)
            .await
            .unwrap()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .list(Some("Edit made during inference"))
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .list(Some("Unpublished cancelled output"))
            .await
            .unwrap()
            .is_empty()
    );
}

struct MediaFixture;
#[async_trait::async_trait]
impl MediaImport for MediaFixture {
    async fn inspect(&self, _: &str) -> Result<serde_json::Value, CapabilityError> {
        unreachable!("transcription uses the import adapter");
    }
    fn recording_id(&self, _: &str) -> Result<String, CapabilityError> {
        Ok("r".into())
    }

    async fn download(&self, _: &str, expected: &str) -> Result<ImportBundle, CapabilityError> {
        assert_eq!(expected, "r");
        let mut b = sources(false);
        b.recording.source_kind = "youtube".into();
        b.tracks.truncate(1);
        Ok(b)
    }
}

#[tokio::test]
async fn media_import_initializes_on_first_full_result_and_stages_retranscription() {
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let processing = service(&tmp, &store, Arc::new(ReviewGoodEngine));
    let media = MediaTranscriptionService::new(
        Arc::new(MediaService::new(
            Arc::new(MediaFixture),
            store.clone(),
            store.clone(),
            Arc::new(
                jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                    &tmp.path().join("test.db"),
                ),
            ),
        )),
        processing,
    );
    let run = || {
        media.transcribe(TranscribeMediaInput {
            url: "https://example.invalid/synthetic".into(),
            model: "selected-asr".into(),
        })
    };
    let first = run().await.unwrap();
    assert!(first.transcription_failure.is_none());
    let initial = &first.runs[0];
    assert!(store.transcript_candidate("r").await.unwrap().is_none());
    let second = run().await.unwrap();
    assert!(second.transcription_failure.is_none());
    let preview = &second.runs[0];
    let current = store.detail("r").await.unwrap().unwrap();
    assert_eq!(current.segments[0].run_id, initial.id);
    assert_ne!(owner(initial).candidate_id, owner(preview).candidate_id);
    assert_eq!(
        store
            .transcript_candidate("r")
            .await
            .unwrap()
            .unwrap()
            .state,
        CandidateState::Ready
    );
}

#[tokio::test]
async fn only_initial_dictation_can_reach_writing_assistance_and_insertion() {
    for (fresh, expected_calls, expected_status) in
        [(true, 2, "inserted"), (false, 0, "retained_after_failure")]
    {
        let (_tmp, store, receipt, calls) =
            dictate_fixture(false, vec![], fresh, Arc::new(ReviewGoodEngine)).await;
        assert_eq!(calls, expected_calls);
        assert_eq!(receipt.status, expected_status, "{:?}", receipt.failure);
        assert_eq!(receipt.raw, "synthetic fixture");
        assert_eq!(
            store.transcript_candidate("r").await.unwrap().is_none(),
            fresh
        );
    }
}

#[tokio::test]
async fn failed_atomic_start_rolls_back_reservation_and_recovery_retries_an_unsettled_worker() {
    let (tmp, store) = database().await;
    let mut b = sources(false);
    b.tracks.truncate(1);
    store.import(&b).await.unwrap();
    let path = tmp.path().join("test.db");
    let pool = open_existing(&path).await.unwrap();
    let store = Arc::new(store);
    let processing = service(&tmp, &store, Arc::new(ReviewGoodEngine));
    sqlx::query(
        "CREATE TRIGGER reject_start BEFORE INSERT ON runs
         BEGIN SELECT RAISE(ABORT, 'synthetic start error'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(matches!(
        processing.run(controlled_request()).await,
        Err(ProcessingError::Persistence(_))
    ));
    assert!(store.transcript_candidate("r").await.unwrap().is_none());
    sqlx::query("DROP TRIGGER reject_start")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_completion BEFORE UPDATE OF status ON runs WHEN NEW.status = 'completed'
         BEGIN SELECT RAISE(ABORT, 'synthetic settlement error'); END",
    ).execute(&pool).await.unwrap();

    assert!(matches!(
        processing.run(controlled_request()).await,
        Err(ProcessingError::Persistence(_))
    ));
    let abandoned = store.pending_runs().await.unwrap().pop().unwrap();
    let previous = owner(&abandoned);
    assert!(processing.retry(&abandoned.id).await.is_err());
    drop(processing);
    drop(store);
    sqlx::query("DROP TRIGGER reject_completion")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let reopened = Arc::new(SqliteStore::new(open_existing(&path).await.unwrap()));
    let ownership = Arc::new(FileProcessingOwnership::for_database(&path).unwrap());
    let recovery = ProcessingRecoveryService::new(reopened.clone(), reopened.clone(), ownership);
    assert_eq!(
        recovery.recover().await.unwrap().interrupted,
        std::slice::from_ref(&abandoned.id)
    );
    let processing = service(&tmp, &reopened, Arc::new(ReviewGoodEngine));
    let completed = processing.retry(&abandoned.id).await.unwrap();
    assert_eq!(owner(&completed), previous);
    let current = reopened.detail("r").await.unwrap().unwrap();
    assert_eq!(current.segments[0].run_id, completed.id);
    assert!(reopened.transcript_candidate("r").await.unwrap().is_none());
}
