//! Desktop speaker decision queue: one runner beside the workbench, durable
//! status refreshes, cancellation and restart recovery over synthetic media.
use super::*;
use crate::speaker_queue::{DecisionQueueError, QueueRefresh, SpeakerQueueController};
use crate::{AudioTrack, ImportBundle, Recording, TrackKind, TranscriptSegment};
use gpui::TestAppContext;
use jesinia_application::{
    AudioPlayback, CapabilityError, LibraryQueries, LibraryWrites, LocalModels, ModelInfo,
    ModelSelection,
    processing::{EmbeddingOutput, EmbeddingRequest, RunWrites, VoiceEmbeddings},
    speakers::{
        CancelSpeakerDecisionOutcome, EnqueueSpeakerDecision, EnqueueSpeakerDecisionOutcome,
        RematchCandidate, RematchDependencies, RematchHistoryService, RematchInput,
        RematchReviewService, RematchService, SpeakerDecisionEvidence, SpeakerDecisionKind,
        SpeakerDecisionQueueQueries, SpeakerDecisionQueueStatus, SpeakerDecisionQueueWrites,
        SpeakerWrites, SuggestionQueueAction,
    },
};
use jesinia_domain::recognition::embedding_identity;
use jesinia_domain::{ProcessingRun, SpeakerInterval, SpeakerProfile, VoiceExample};
use jesinia_infrastructure::audio::LocalAudioIdentity;
use jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership;
use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::runtime::Runtime;
use tokio::sync::Notify;

const FIRST: &str = "queue-first";
const SECOND: &str = "queue-second";
const MANY: &str = "queue-many";
const PERSON: &str = "person";
const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct QueueVoices {
    calls: AtomicUsize,
    hold_next: AtomicBool,
    entered: Notify,
    resume: Notify,
}

impl QueueVoices {
    fn hold_next(&self) {
        self.hold_next.store(true, Ordering::SeqCst);
    }

    fn release(&self) {
        self.resume.notify_one();
    }
}

#[async_trait::async_trait]
impl VoiceEmbeddings for QueueVoices {
    async fn embed(&self, request: &EmbeddingRequest) -> Result<EmbeddingOutput, CapabilityError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.hold_next.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        let (model, revision) = embedding_identity(&request.model, "1").expect("supported model");
        Ok(EmbeddingOutput {
            model: model.into(),
            revision,
            vector: vec![1., 0., 0.],
            metrics: serde_json::json!({}),
        })
    }
}

#[async_trait::async_trait]
impl LocalModels for QueueVoices {
    async fn selection(&self) -> Result<ModelSelection, CapabilityError> {
        Ok(ModelSelection {
            embedding: "speakrs-community-1-cpu".into(),
            ..Default::default()
        })
    }

    async fn readiness(&self, id: &str) -> Result<ModelInfo, CapabilityError> {
        Ok(ModelInfo {
            experimental_word_timestamps: false,
            id: id.into(),
            category: "embedding".into(),
            revision: "1".into(),
            installed: true,
            verified: true,
            bytes: None,
            license: "synthetic".into(),
            path: None,
            detail: serde_json::json!({"provides_voice_embeddings": true}),
        })
    }

    async fn list(&self) -> Result<Vec<ModelInfo>, CapabilityError> {
        Ok(vec![])
    }

    async fn select(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }

    async fn select_embedding(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }

    async fn install(&self, _: &str) -> Result<ModelInfo, CapabilityError> {
        unreachable!()
    }

    async fn verify(&self, _: &str) -> Result<ModelInfo, CapabilityError> {
        unreachable!()
    }

    async fn remove(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }
}

#[async_trait::async_trait]
impl AudioPlayback for QueueVoices {
    async fn play(&self, _: &AudioTrack, _: i64, _: i64) -> Result<(), CapabilityError> {
        Ok(())
    }

    async fn play_from(&self, _: &AudioTrack, _: i64) -> Result<(), CapabilityError> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl jesinia_application::voice_review::ClipScreener for QueueVoices {
    async fn measure(
        &self,
        _: &AudioTrack,
        _: &[(i64, i64)],
    ) -> Result<Vec<Option<jesinia_domain::voice_samples::ClipLevels>>, CapabilityError> {
        unreachable!()
    }
}

fn bundle(root: &Path, recording: &str, turns: &[(&str, i64)], duration_ms: i64) -> ImportBundle {
    let track = format!("{recording}-track");
    let audio = root.join(format!("{recording}.wav"));
    fs::write(&audio, format!("synthetic audio for {recording}")).unwrap();
    ImportBundle {
        recording: Recording {
            id: recording.into(),
            source_key: format!("fixture:{recording}"),
            source_kind: "meeting".into(),
            source_title: format!("Synthetic {recording}"),
            title_override: None,
            generated_title: None,
            created_at: "2026-01-01".into(),
            duration_ms: Some(duration_ms),
            metadata: serde_json::json!({}),
        },
        tracks: vec![AudioTrack {
            id: track.clone(),
            recording_id: recording.into(),
            kind: TrackKind::System,
            path: audio.display().to_string(),
            start_offset_ms: Some(0),
            sample_rate: Some(16_000),
            duration_ms: Some(duration_ms),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: serde_json::json!({}),
        }],
        segments: turns
            .iter()
            .enumerate()
            .map(|(ordinal, (id, start))| TranscriptSegment {
                id: (*id).into(),
                recording_id: recording.into(),
                run_id: format!("import:{recording}"),
                track_id: Some(track.clone()),
                ordinal,
                start_ms: Some(*start),
                end_ms: Some(*start + 4_000),
                text: format!("Synthetic words {id}"),
                speaker_claim: None,
                evidence: serde_json::json!({"local_start_ms": start, "local_end_ms": start + 4_000}),
            })
            .collect(),
        original: serde_json::json!({}),
        warnings: vec![],
    }
}

async fn detect(store: &SqliteStore, recording: &str) {
    let track = format!("{recording}-track");
    let mut run = ProcessingRun {
        id: format!("speakers-{recording}"),
        recording_id: recording.into(),
        kind: "diarization".into(),
        model: "synthetic".into(),
        model_revision: "1".into(),
        status: "running".into(),
        started_at: "2026-01-02".into(),
        completed_at: None,
        configuration: serde_json::json!({"track": {"id": track}, "request": {}}),
        result: serde_json::json!({}),
        error: None,
    };
    store.start(&run).await.unwrap();
    run.status = "completed".into();
    run.result = serde_json::json!({
        "intervals": [SpeakerInterval {
            start_ms: 0,
            end_ms: 12_000,
            speaker: "anonymous-0".into(),
            track_id: Some(track),
        }]
    });
    store.finish(&run, &[]).await.unwrap();
}

async fn seed_example(store: &SqliteStore) {
    let (model, revision) = embedding_identity("speakrs-community-1-cpu", "1").unwrap();
    store
        .enroll(&VoiceExample {
            id: "outside-example".into(),
            profile_id: PERSON.into(),
            recording_id: "elsewhere".into(),
            track_id: "elsewhere-track".into(),
            start_ms: 0,
            end_ms: 4_000,
            model: model.into(),
            revision,
            capture_domain: "system".into(),
            vector: vec![0.99, 0.14, 0.],
            verified_at: "2026-01-01".into(),
        })
        .await
        .unwrap();
}

async fn seed_expired_claim(store: &SqliteStore) {
    let detail = store.detail(FIRST).await.unwrap().unwrap();
    for (id, target) in [
        ("restart-decision", "first-0"),
        ("restart-queued", "first-1"),
    ] {
        let target = target.to_owned();
        let evidence =
            SpeakerDecisionEvidence::review(&detail, std::slice::from_ref(&target)).unwrap();
        let item = EnqueueSpeakerDecision {
            id: id.into(),
            recording_id: FIRST.into(),
            decision: SpeakerDecisionKind::Individual {
                segment_id: target,
                profile_id: None,
            },
            evidence,
            enqueued_at: "2026-01-01T00:00:00Z".into(),
        };
        store.enqueue_speaker_decision(&item).await.unwrap();
    }
    let claimed = store
        .claim_next_speaker_decision(
            "old-desktop",
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:01:00Z",
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, "restart-decision");
}

struct Desk {
    fixture: tempfile::TempDir,
    cx: TestAppContext,
    view: Entity<Workbench>,
    runtime: Arc<Runtime>,
    store: Arc<SqliteStore>,
    voices: Arc<QueueVoices>,
    _release: ReleaseOnDrop,
}

fn launch_desk(extra_many: bool, restart_claim: bool) -> Desk {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(Runtime::new().unwrap());
    fixture_library(root, &runtime);
    super::recognition_checks::configure_verified_embedding(root, &runtime);
    let first_turns = [
        ("first-0", 0),
        ("first-1", 5_000),
        ("first-2", 10_000),
        ("first-3", 15_000),
        ("first-4", 20_000),
    ];
    let second_turns = [("second-0", 0), ("second-1", 5_000)];
    let many_turns: Vec<(String, i64)> = (0..80)
        .map(|i| (format!("many-{i:02}"), i as i64 * 1_000))
        .collect();
    let store = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(
            open_existing(&root.join("jesinia.db")).await.unwrap(),
        ));
        store
            .import(&bundle(root, FIRST, &first_turns, 30_000))
            .await
            .unwrap();
        store
            .import(&bundle(root, SECOND, &second_turns, 12_000))
            .await
            .unwrap();
        detect(&store, SECOND).await;
        store
            .create_profile(&SpeakerProfile {
                id: PERSON.into(),
                name: "Synthetic Person".into(),
                created_at: "2026-01-01".into(),
            })
            .await
            .unwrap();
        seed_example(&store).await;
        if extra_many {
            let turns: Vec<(&str, i64)> = many_turns
                .iter()
                .map(|(id, start)| (id.as_str(), *start))
                .collect();
            store
                .import(&bundle(root, MANY, &turns, 120_000))
                .await
                .unwrap();
        }
        if restart_claim {
            seed_expired_claim(&store).await;
        }
        store
    });
    let voices = Arc::new(QueueVoices::default());
    crate::TEST_VOICE.set(Some(crate::TestVoice {
        player: voices.clone(),
        screener: voices.clone(),
        embeddings: voices.clone(),
        models: voices.clone(),
    }));
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
            .unwrap();
    let (_events, launch) = prepare_desktop(
        root.to_path_buf(),
        runtime.clone(),
        reservation,
        #[cfg(feature = "performance")]
        None,
        #[cfg(not(feature = "performance"))]
        (),
        bridge.into(),
        None,
        false,
    )
    .unwrap();
    let cx = super::transcript_review_checks::context();
    let release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    cx.run_until_parked();
    let view = cx.update(|cx| cx.global::<Desktop>().view.clone());
    Desk {
        fixture,
        cx,
        view,
        runtime,
        store,
        voices,
        _release: release,
    }
}

fn wait_for(desk: &Desk, what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        desk.cx.run_until_parked();
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn controller(desk: &Desk) -> SpeakerQueueController {
    desk.cx
        .update(|cx| desk.view.read(cx).speaker_queue.clone())
}

fn refresh(
    desk: &Desk,
    controller: &SpeakerQueueController,
    recording: &str,
) -> crate::speaker_queue::RecordingQueueStatus {
    match desk
        .runtime
        .block_on(controller.refresh_recording(recording))
        .unwrap()
    {
        QueueRefresh::Current(status) => status,
        QueueRefresh::Stale => panic!("a fresh refresh was stale"),
    }
}

fn open_first(desk: &Desk) {
    desk.cx.update(|cx| {
        desk.view
            .update(cx, |view, cx| view.open_recording(FIRST.into(), cx))
    });
    wait_for(desk, "first recording detail", || {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            !view.busy()
                && view
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.recording.id == FIRST)
        })
    });
}

fn rematch_candidates(desk: &Desk, recording: &str) -> Vec<RematchCandidate> {
    let database = desk.fixture.path().join("jesinia.db");
    let ownership = Arc::new(LocalRecordingWorkOwnership::new(&database));
    let files: Arc<dyn jesinia_application::audio_locations::AudioFileIdentityReader> =
        Arc::new(LocalAudioIdentity);
    let rematch = RematchService::new(RematchDependencies {
        library: desk.store.clone(),
        speakers: desk.store.clone(),
        embeddings: desk.voices.clone(),
        models: desk.voices.clone(),
        ownership: ownership.clone(),
        work: desk.store.clone(),
        files: files.clone(),
        history: desk.store.clone(),
    });
    let history = RematchHistoryService::new(
        desk.store.clone(),
        desk.voices.clone(),
        ownership,
        desk.store.clone(),
        files.clone(),
    );
    let review = RematchReviewService::new(desk.store.clone(), files);
    desk.runtime.block_on(async {
        let report = rematch
            .rematch(RematchInput {
                recording_id: recording.into(),
                cancel: Arc::new(AtomicBool::new(false)),
            })
            .await
            .unwrap();
        history.save(&report).await.unwrap();
        review.candidates(recording).await.unwrap()
    })
}

#[test]
fn queue_runs_beside_navigation_reading_and_playback_while_first_job_is_held() {
    let desk = launch_desk(false, false);
    let controller = controller(&desk);
    open_first(&desk);
    let first_detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    refresh(&desk, &controller, FIRST);

    desk.voices.hold_next();
    let first_id = match desk
        .runtime
        .block_on(controller.enqueue_individual(
            &first_detail,
            "first-0".into(),
            Some(PERSON.into()),
        ))
        .unwrap()
    {
        EnqueueSpeakerDecisionOutcome::Enqueued(entry) => entry.id,
        EnqueueSpeakerDecisionOutcome::Duplicate(_) => panic!("first decision duplicated"),
    };
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first extraction was not held");

    // Queue inference belongs to the runner, not Workbench task count or busy.
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert!(
            !view.busy(),
            "queue inference must not make the workbench busy"
        );
        assert_eq!(view.pending, 0);
        assert_eq!(view.activity_count(), 0);
    });

    let group_id = match desk
        .runtime
        .block_on(controller.enqueue_group(
            &first_detail,
            PERSON.into(),
            vec!["first-1".into(), "first-2".into()],
        ))
        .unwrap()
    {
        EnqueueSpeakerDecisionOutcome::Enqueued(entry) => entry.id,
        EnqueueSpeakerDecisionOutcome::Duplicate(_) => panic!("group duplicated"),
    };
    let extra_id = match desk
        .runtime
        .block_on(controller.enqueue_individual(
            &first_detail,
            "first-3".into(),
            Some(PERSON.into()),
        ))
        .unwrap()
    {
        EnqueueSpeakerDecisionOutcome::Enqueued(entry) => entry.id,
        EnqueueSpeakerDecisionOutcome::Duplicate(_) => panic!("extra decision duplicated"),
    };
    let cancelled_id = match desk
        .runtime
        .block_on(controller.enqueue_individual(
            &first_detail,
            "first-4".into(),
            Some(PERSON.into()),
        ))
        .unwrap()
    {
        EnqueueSpeakerDecisionOutcome::Enqueued(entry) => entry.id,
        EnqueueSpeakerDecisionOutcome::Duplicate(_) => panic!("cancel target duplicated"),
    };
    assert!(matches!(
        desk.runtime
            .block_on(controller.cancel_decision(&cancelled_id))
            .unwrap(),
        CancelSpeakerDecisionOutcome::Cancelled(entry) if entry.id == cancelled_id
    ));
    let held = refresh(&desk, &controller, FIRST);
    assert_eq!(held.entries.len(), 4);
    assert_eq!(held.count(SpeakerDecisionQueueStatus::Claimed), 1);
    assert_eq!(held.count(SpeakerDecisionQueueStatus::Queued), 2);
    assert_eq!(held.count(SpeakerDecisionQueueStatus::Cancelled), 1);
    assert!(held.entries.iter().any(|entry| entry.id == first_id));
    assert!(held.entries.iter().any(|entry| entry.id == group_id));
    assert!(held.entries.iter().any(|entry| entry.id == extra_id));

    // Navigate away and open another recording while the first job is held.
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, cx| {
            view.navigate(Area::Speakers, cx);
            view.navigate(Area::Library, cx);
            view.open_recording(SECOND.into(), cx);
        })
    });
    wait_for(&desk, "second recording readable", || {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            !view.busy()
                && view
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.recording.id == SECOND)
        })
    });
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, cx| {
            assert_eq!(view.selected_track.as_deref(), Some("queue-second-track"));
            view.play(cx);
        });
    });
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert!(
            view.test_plays.iter().any(|play| {
                play.recording_id == SECOND
                    && play.track_id == "queue-second-track"
                    && play.start_ms == 0
                    && play.duration_ms == 10_000
            }),
            "playback should still reach the original source while inference is held"
        );
        assert!(!view.busy());
        assert!(
            view.detail
                .as_ref()
                .is_some_and(|detail| detail.segments.len() == 2)
        );
    });
    let still_held = refresh(&desk, &controller, FIRST);
    assert_eq!(still_held.count(SpeakerDecisionQueueStatus::Claimed), 1);
    assert_eq!(still_held.count(SpeakerDecisionQueueStatus::Queued), 2);
    assert_eq!(still_held.count(SpeakerDecisionQueueStatus::Cancelled), 1);

    desk.voices.release();
    wait_for(&desk, "all decisions settle after release", || {
        let status = refresh(&desk, &controller, FIRST);
        status.entries.len() == 4
            && status.count(SpeakerDecisionQueueStatus::Settled) == 3
            && status.count(SpeakerDecisionQueueStatus::Cancelled) == 1
    });
    let settled = refresh(&desk, &controller, FIRST);
    for id in [&first_id, &group_id, &extra_id] {
        let entry = settled
            .entries
            .iter()
            .find(|entry| &entry.id == id)
            .unwrap();
        assert!(matches!(
            entry.outcome,
            Some(jesinia_application::speakers::SpeakerDecisionOutcome::Applied { .. })
        ));
    }
    let detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    for segment in ["first-0", "first-1", "first-2", "first-3"] {
        let corrections: Vec<_> = detail
            .corrections
            .iter()
            .filter(|correction| correction.segment_id == segment)
            .collect();
        assert_eq!(corrections.len(), 1, "{segment}");
        assert_eq!(corrections[0].action, "assign");
        assert_eq!(corrections[0].profile_id.as_deref(), Some(PERSON));
    }
    assert!(
        detail
            .corrections
            .iter()
            .all(|correction| correction.segment_id != "first-4")
    );
    desk.runtime.block_on(controller.shutdown()).unwrap();
}

#[test]
fn exact_suggestion_enqueue_cancel_and_settlement_use_the_reviewed_candidate() {
    let desk = launch_desk(false, false);
    let controller = controller(&desk);
    let candidates = rematch_candidates(&desk, SECOND);
    assert!(
        candidates.len() >= 2,
        "fixture needs two exact suggestions, got {}",
        candidates.len()
    );
    let detail = desk
        .runtime
        .block_on(desk.store.detail(SECOND))
        .unwrap()
        .unwrap();
    refresh(&desk, &controller, SECOND);

    desk.voices.hold_next();
    let first = desk
        .runtime
        .block_on(controller.enqueue_suggestion(
            &detail,
            &candidates[0],
            SuggestionQueueAction::Accept,
            None,
        ))
        .unwrap();
    let EnqueueSpeakerDecisionOutcome::Enqueued(first_entry) = first else {
        panic!("first suggestion duplicated");
    };
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("suggestion extraction was not held");
    let second = desk
        .runtime
        .block_on(controller.enqueue_suggestion(
            &detail,
            &candidates[1],
            SuggestionQueueAction::Accept,
            None,
        ))
        .unwrap();
    let EnqueueSpeakerDecisionOutcome::Enqueued(second_entry) = second else {
        panic!("second suggestion duplicated");
    };
    assert!(matches!(
        desk.runtime
            .block_on(controller.cancel_decision(&first_entry.id))
            .unwrap(),
        CancelSpeakerDecisionOutcome::Cancelled(entry) if entry.id == first_entry.id
    ));
    desk.voices.release();
    wait_for(&desk, "suggestions settle", || {
        let status = refresh(&desk, &controller, SECOND);
        status.entries.len() == 2
            && status.count(SpeakerDecisionQueueStatus::Settled) == 1
            && status.count(SpeakerDecisionQueueStatus::Cancelled) == 1
    });
    let status = refresh(&desk, &controller, SECOND);
    let cancelled = status
        .entries
        .iter()
        .find(|entry| entry.id == first_entry.id)
        .unwrap();
    assert_eq!(cancelled.status, SpeakerDecisionQueueStatus::Cancelled);
    let settled = status
        .entries
        .iter()
        .find(|entry| entry.id == second_entry.id)
        .unwrap();
    assert_eq!(settled.status, SpeakerDecisionQueueStatus::Settled);
    let SpeakerDecisionKind::Suggestion {
        candidate,
        action,
        replacement_profile_id,
    } = &settled.decision
    else {
        panic!("queued suggestion lost its kind");
    };
    assert_eq!(candidate.segment_id, candidates[1].segment_id);
    assert_eq!(candidate.pass_id, candidates[1].pass_id);
    assert_eq!(candidate.evidence, candidates[1].evidence);
    assert_eq!(*action, SuggestionQueueAction::Accept);
    assert!(replacement_profile_id.is_none());
    assert!(matches!(
        settled.outcome,
        Some(jesinia_application::speakers::SpeakerDecisionOutcome::Applied { .. })
    ));

    let detail = desk
        .runtime
        .block_on(desk.store.detail(SECOND))
        .unwrap()
        .unwrap();
    let chosen: Vec<_> = detail
        .corrections
        .iter()
        .filter(|correction| correction.segment_id == candidates[1].segment_id)
        .collect();
    assert_eq!(chosen.len(), 1);
    assert_eq!(chosen[0].profile_id.as_deref(), Some(PERSON));
    assert!(
        detail
            .corrections
            .iter()
            .all(|correction| correction.segment_id != candidates[0].segment_id)
    );
    desk.runtime.block_on(controller.shutdown()).unwrap();
}

#[test]
fn recording_status_refresh_guards_stale_generations_and_scopes_updates() {
    let desk = launch_desk(false, false);
    let controller = controller(&desk);
    let mut updates = controller.subscribe();
    let old = controller.begin_refresh(FIRST);
    let new = controller.begin_refresh(FIRST);
    let other = controller.begin_refresh(SECOND);
    assert!(!controller.is_current_refresh(&old));
    assert!(controller.is_current_refresh(&new));
    assert_eq!(
        desk.runtime.block_on(controller.read_refresh(old)).unwrap(),
        QueueRefresh::Stale
    );
    assert!(updates.try_recv().is_err(), "stale read must not notify");
    let QueueRefresh::Current(current) = desk
        .runtime
        .block_on(controller.read_refresh(new.clone()))
        .unwrap()
    else {
        panic!("newest refresh was stale");
    };
    assert_eq!(current.recording_id, FIRST);
    assert_eq!(current.generation, new.generation());
    assert_eq!(controller.snapshot(FIRST), Some(current.clone()));
    assert_eq!(updates.try_recv().unwrap().recording_id, FIRST);
    assert!(controller.snapshot(SECOND).is_none());

    let QueueRefresh::Current(second) = desk
        .runtime
        .block_on(controller.read_refresh(other))
        .unwrap()
    else {
        panic!("second recording refresh was stale");
    };
    assert_eq!(second.recording_id, SECOND);
    assert_eq!(controller.snapshot(FIRST), Some(current));
    assert_eq!(controller.snapshot(SECOND), Some(second));
    desk.runtime.block_on(controller.shutdown()).unwrap();
}

#[test]
fn runner_broadcast_lag_recovers_durable_recording_status() {
    let desk = launch_desk(true, false);
    let controller = controller(&desk);
    let detail = desk
        .runtime
        .block_on(desk.store.detail(MANY))
        .unwrap()
        .unwrap();
    refresh(&desk, &controller, MANY);
    controller.pause_runner_events();
    let first = "many-00".to_owned();
    desk.runtime
        .block_on(controller.enqueue_individual(&detail, first, None))
        .unwrap();
    desk.runtime
        .block_on(async {
            tokio::time::timeout(WAIT, controller.wait_runner_events_paused()).await
        })
        .expect("event watcher did not pause");
    for i in 1..80 {
        desk.runtime
            .block_on(controller.enqueue_individual(&detail, format!("many-{i:02}"), None))
            .unwrap();
    }
    wait_for(
        &desk,
        "all durable rows settled while events paused",
        || {
            let rows = desk
                .runtime
                .block_on(desk.store.speaker_decision_queue(MANY))
                .unwrap();
            rows.len() == 80
                && rows
                    .iter()
                    .all(|entry| entry.status == SpeakerDecisionQueueStatus::Settled)
        },
    );
    assert_eq!(controller.lag_recoveries(), 0);
    controller.resume_runner_events();
    wait_for(&desk, "lagged event stream recovered", || {
        controller.lag_recoveries() > 0
            && controller
                .snapshot(MANY)
                .is_some_and(|status| status.entries.len() == 80 && status.all_terminal())
    });
    assert!(controller.lag_recoveries() > 0);
    let status = controller.snapshot(MANY).unwrap();
    assert_eq!(status.count(SpeakerDecisionQueueStatus::Settled), 80);
    desk.runtime.block_on(controller.shutdown()).unwrap();
}

#[test]
fn desktop_launch_recovers_an_expired_claim_from_the_previous_runner() {
    let desk = launch_desk(false, true);
    let controller = controller(&desk);
    wait_for(&desk, "expired claim recovered and settled", || {
        let rows = desk
            .runtime
            .block_on(desk.store.speaker_decision_queue(FIRST))
            .unwrap();
        rows.len() == 2
            && rows.iter().all(|entry| {
                entry.status == SpeakerDecisionQueueStatus::Settled
                    && matches!(
                        entry.outcome,
                        Some(jesinia_application::speakers::SpeakerDecisionOutcome::Applied { .. })
                    )
            })
    });
    let status = refresh(&desk, &controller, FIRST);
    assert_eq!(status.entries.len(), 2);
    for id in ["restart-decision", "restart-queued"] {
        let entry = status.entries.iter().find(|entry| entry.id == id).unwrap();
        assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
        assert!(entry.claim.is_none());
    }
    let detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    assert_eq!(detail.corrections.len(), 2);
    for segment in ["first-0", "first-1"] {
        let correction = detail
            .corrections
            .iter()
            .find(|correction| correction.segment_id == segment)
            .unwrap();
        assert_eq!(correction.action, "unknown");
    }
    desk.runtime.block_on(controller.shutdown()).unwrap();
}

#[test]
fn quit_waits_for_the_active_queue_decision_and_rejects_new_queue_work() {
    let desk = launch_desk(false, false);
    let controller = controller(&desk);
    open_first(&desk);
    let detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    refresh(&desk, &controller, FIRST);
    desk.voices.hold_next();
    desk.runtime
        .block_on(controller.enqueue_individual(&detail, "first-0".into(), Some(PERSON.into())))
        .unwrap();
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first extraction was not held");
    window_action(&desk.cx, Control::Quit);
    desk.cx.run_until_parked();
    assert!(controller.admission_closed());
    assert!(matches!(
        desk.runtime.block_on(controller.enqueue_individual(
            &detail,
            "first-1".into(),
            Some(PERSON.into())
        )),
        Err(DecisionQueueError::ShuttingDown)
    ));
    desk.cx.run_until_parked();
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert!(view.queue_shutdown_started);
        assert!(!view.queue_shutdown_complete);
        assert!(view.quit.draining());
    });
    desk.voices.release();
    wait_for(&desk, "queue shutdown completes before exit", || {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.queue_shutdown_complete && view.quit.phase == QuitPhase::Exiting
        })
    });
    let detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    assert_eq!(detail.corrections.len(), 1);
    assert_eq!(detail.corrections[0].segment_id, "first-0");
    let rows = desk
        .runtime
        .block_on(desk.store.speaker_decision_queue(FIRST))
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, SpeakerDecisionQueueStatus::Settled);
}
