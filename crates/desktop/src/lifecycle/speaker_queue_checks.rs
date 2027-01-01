//! Desktop speaker decision queue: one runner beside the workbench, durable
//! status refreshes, cancellation and restart recovery over synthetic media.
use super::*;
use crate::speaker_queue::{DecisionQueueError, QueueRefresh, SpeakerQueueController};
use crate::{AudioTrack, ImportBundle, Recording, TrackKind, TranscriptSegment};
use gpui::{TestAppContext, VisualTestContext};
use jesinia_application::{
    AudioPlayback, CapabilityError, LibraryQueries, LibraryWrites, LocalModels, ModelInfo,
    ModelSelection,
    processing::{EmbeddingOutput, EmbeddingRequest, RunWrites, VoiceEmbeddings},
    speakers::{
        CancelSpeakerDecisionOutcome, CorrectSegmentInput, EnqueueSpeakerDecision,
        EnqueueSpeakerDecisionOutcome, RematchCandidate, RematchDependencies,
        RematchHistoryQueries, RematchHistoryService, RematchInput, RematchReviewService,
        RematchService, SpeakerDecisionEvidence, SpeakerDecisionKind, SpeakerDecisionOutcome,
        SpeakerDecisionQueueEntry, SpeakerDecisionQueueQueries, SpeakerDecisionQueueStatus,
        SpeakerDecisionQueueWrites, SpeakerQueries, SpeakerWrites, SuggestionQueueAction,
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
    completed: AtomicUsize,
    hold_next: AtomicBool,
    hold_all: AtomicBool,
    fail_next: AtomicBool,
    hold_playback: AtomicBool,
    entered: Notify,
    resume: Notify,
    playback_entered: Notify,
    playback_resume: Notify,
}

impl QueueVoices {
    fn hold_next(&self) {
        self.hold_next.store(true, Ordering::SeqCst);
    }

    fn hold_every(&self) {
        self.hold_all.store(true, Ordering::SeqCst);
    }

    fn stop_holding(&self) {
        self.hold_all.store(false, Ordering::SeqCst);
    }

    fn release(&self) {
        self.resume.notify_one();
    }
}

#[async_trait::async_trait]
impl VoiceEmbeddings for QueueVoices {
    async fn embed(&self, request: &EmbeddingRequest) -> Result<EmbeddingOutput, CapabilityError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.hold_next.swap(false, Ordering::SeqCst) || self.hold_all.load(Ordering::SeqCst) {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        self.completed.fetch_add(1, Ordering::SeqCst);
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(CapabilityError::message("synthetic model failure"));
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
        if self.hold_playback.swap(false, Ordering::SeqCst) {
            self.playback_entered.notify_one();
            self.playback_resume.notified().await;
        }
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
    fixture: Arc<tempfile::TempDir>,
    cx: TestAppContext,
    view: Entity<Workbench>,
    visual: VisualTestContext,
    runtime: Arc<Runtime>,
    store: Arc<SqliteStore>,
    voices: Arc<QueueVoices>,
    _release: ReleaseOnDrop,
}

fn prepare_desk_fixture(
    root: &Path,
    runtime: &Runtime,
    extra_many: bool,
    restart_claim: bool,
) -> Arc<SqliteStore> {
    let first_turns = [
        ("first-0", 0),
        ("first-1", 5_000),
        ("first-2", 10_000),
        ("first-3", 15_000),
        ("first-4", 20_000),
    ];
    let second_turns = [("second-0", 0), ("second-1", 5_000)];
    let many_turns: Vec<(String, i64)> = (0..80)
        .map(|i| (format!("many-{i:02}"), i as i64 * 5_000))
        .collect();
    runtime.block_on(async {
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
                .import(&bundle(root, MANY, &turns, 420_000))
                .await
                .unwrap();
        }
        if restart_claim {
            seed_expired_claim(&store).await;
        }
        store
    })
}

fn launch_desk_with_fixture(
    fixture: Arc<tempfile::TempDir>,
    runtime: Arc<Runtime>,
    store: Arc<SqliteStore>,
    voices: Arc<QueueVoices>,
) -> Desk {
    let root = fixture.path();
    let bridge = helper(root);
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
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(1800.)));
    Desk {
        fixture,
        cx,
        view,
        visual,
        runtime,
        store,
        voices,
        _release: release,
    }
}

fn launch_desk(extra_many: bool, restart_claim: bool) -> Desk {
    let fixture = Arc::new(tempfile::tempdir().unwrap());
    let runtime = Arc::new(Runtime::new().unwrap());
    let root = fixture.path();
    fixture_library(root, &runtime);
    super::recognition_checks::configure_verified_embedding(root, &runtime);
    let store = prepare_desk_fixture(root, &runtime, extra_many, restart_claim);
    let voices = Arc::new(QueueVoices::default());
    launch_desk_with_fixture(fixture, runtime, store, voices)
}

/// A disposable library with detection data for the first recording, prepared
/// for a genuine quit and relaunch over the same database and audio files.
fn launch_relaunchable_desk() -> Desk {
    let fixture = Arc::new(tempfile::tempdir().unwrap());
    let runtime = Arc::new(Runtime::new().unwrap());
    let root = fixture.path();
    fixture_library(root, &runtime);
    super::recognition_checks::configure_verified_embedding(root, &runtime);
    let store = prepare_desk_fixture(root, &runtime, false, false);
    runtime.block_on(detect(&store, FIRST));
    let voices = Arc::new(QueueVoices::default());
    launch_desk_with_fixture(fixture, runtime, store, voices)
}

/// Launch a new desktop over an existing disposable library, optionally holding
/// the first recovered job before extraction finishes.
fn relaunch_desk(fixture: &Arc<tempfile::TempDir>, hold_every: bool) -> Desk {
    let runtime = Arc::new(Runtime::new().unwrap());
    let root = fixture.path();
    let store = runtime.block_on(async {
        Arc::new(SqliteStore::new(
            open_existing(&root.join("jesinia.db")).await.unwrap(),
        ))
    });
    let voices = Arc::new(QueueVoices::default());
    if hold_every {
        voices.hold_every();
    }
    launch_desk_with_fixture(fixture.clone(), runtime, store, voices)
}

fn draw(desk: &mut Desk) {
    desk.visual.update(|window, cx| window.draw(cx).clear(cx));
}

fn click(desk: &mut Desk, selector: &'static str) {
    super::transcript_review_checks::click(&mut desk.visual, selector);
    desk.visual.run_until_parked();
}

fn wait_ui(desk: &mut Desk, what: &str, mut ready: impl FnMut(&mut Desk) -> bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        desk.cx.run_until_parked();
        draw(desk);
        desk.visual.run_until_parked();
        if ready(desk) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn open_first_ui(desk: &mut Desk) {
    wait_ui(desk, "library rows", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).records.iter().any(|row| row.id == FIRST))
    });
    click(desk, "recording-row:queue-first");
    wait_ui(desk, "first recording eligible", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == FIRST)
                && !view.busy()
                && view.speaker_queue_view.settled()
                && view.speaker_eligibility_settled()
        })
    });
}

fn open_first_review_while_queue_pending(desk: &mut Desk) {
    wait_ui(desk, "reopened library rows", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).records.iter().any(|row| row.id == FIRST))
    });
    click(desk, "recording-row:queue-first");
    wait_ui(desk, "reopened first recording eligible", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == FIRST)
                && !view.busy()
                && view.speaker_eligibility_settled()
        })
    });
    click(desk, "speaker-review-view");
    wait_ui(desk, "reopened review ready", |desk| {
        desk.visual.debug_bounds("rematch-start").is_some()
    });
}

fn open_second_ui(desk: &mut Desk) {
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, cx| {
            view.navigate(Area::Library, cx);
            view.library_list_only = false;
            view.open_recording(SECOND.into(), cx);
        });
    });
    wait_ui(desk, "second recording eligible", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == SECOND)
                && !view.busy()
                && view.speaker_queue_view.settled()
                && view.speaker_eligibility_settled()
        })
    });
}

fn saved_passes(
    desk: &Desk,
    recording: &str,
) -> Vec<jesinia_application::speakers::SavedRematchPass> {
    desk.runtime
        .block_on(desk.store.latest_rematch_passes(recording))
        .unwrap()
}

fn open_first_review(desk: &mut Desk) {
    open_first_ui(desk);
    click(desk, "speaker-review-view");
    wait_ui(desk, "first review ready", |desk| {
        desk.visual.debug_bounds("rematch-start").is_some()
    });
}

fn wait_for_within(desk: &Desk, wait: Duration, what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + wait;
    loop {
        desk.cx.run_until_parked();
        if ready() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for(desk: &Desk, what: &str, ready: impl FnMut() -> bool) {
    wait_for_within(desk, WAIT, what, ready);
}

fn click_dynamic(desk: &mut Desk, selector: &str) {
    let selector = Box::leak(selector.to_owned().into_boxed_str());
    click(desk, selector);
}

fn assert_review_choices_ready(desk: &mut Desk, id: &str, expect_choice_focus: bool) {
    draw(desk);
    let viewport = desk.visual.update(|window, _| window.viewport_size());
    let viewport = gpui::Bounds::new(gpui::point(gpui::px(0.), gpui::px(0.)), viewport);
    for selector in [format!("unknown-{id}"), format!("assign-{id}-person")] {
        let leaked = Box::leak(selector.clone().into_boxed_str());
        let rect = desk
            .visual
            .debug_bounds(leaked)
            .unwrap_or_else(|| panic!("missing {selector}"));
        assert!(
            viewport.contains(&rect.center()),
            "{selector} is outside the viewport: {rect:?} in {viewport:?}"
        );
    }
    if expect_choice_focus {
        let (focused, expected) = desk.visual.update(|window, cx| {
            let view = desk.view.read(cx);
            let expected = view
                .editor_focus
                .borrow()
                .get(&format!("unknown-{id}"))
                .cloned();
            (window.focused(cx), expected)
        });
        assert_eq!(
            focused, expected,
            "focus should stay on the next row's first speaker choice"
        );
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
    for _ in 0..200 {
        let result = if controller.snapshot(recording).is_some() {
            desk.runtime
                .block_on(controller.refresh_recording(recording))
                .unwrap()
        } else {
            let ticket = controller.watch_recording(recording);
            desk.runtime
                .block_on(controller.read_refresh(ticket))
                .unwrap()
        };
        match result {
            QueueRefresh::Current(status) => return status,
            QueueRefresh::Stale => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    panic!("a fresh refresh was repeatedly stale");
}

fn enqueue_individual(
    desk: &Desk,
    controller: &SpeakerQueueController,
    detail: &jesinia_application::RecordingDetail,
    segment: &str,
    profile: Option<&str>,
) -> Result<EnqueueSpeakerDecisionOutcome, DecisionQueueError> {
    let item = controller.prepare_individual(detail, segment, profile)?;
    desk.runtime.block_on(controller.enqueue_prepared(item))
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
fn speaker_review_slow_first_choice_queues_second_cancels_and_keeps_draft_on_completion() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    click(&mut desk, "speaker-review-view");

    // First choice is held during extraction.
    desk.voices.hold_next();
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first extraction was not held");
    wait_ui(&mut desk, "first choice pending", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view
                .status
                .as_ref()
                .is_some_and(|status| {
                    status.entries.iter().any(|entry| {
                        matches!(
                            &entry.decision,
                            SpeakerDecisionKind::Individual { segment_id, profile_id }
                                if segment_id == "first-0" && profile_id.as_deref() == Some(PERSON)
                        ) && entry.status == SpeakerDecisionQueueStatus::Claimed
                    })
                })
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("queue-pending-0").is_some());
    assert!(desk.visual.debug_bounds("queue-cancel-first-0").is_some());
    assert!(
        desk.visual
            .debug_bounds("review-state-0-Unresolved")
            .is_some()
    );
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert!(
            !view.busy(),
            "held inference must not disable other choices"
        );
        assert_eq!(view.pending, 0);
        assert!(
            !view
                .detail
                .as_ref()
                .unwrap()
                .corrections
                .iter()
                .any(|correction| correction.segment_id == "first-0"),
            "pending must not look confirmed"
        );
    });
    for width in [560., 720., 1100.] {
        desk.visual
            .simulate_resize(gpui::size(gpui::px(width), gpui::px(900.)));
        draw(&mut desk);
        let reader =
            super::transcript_review_checks::bounds(&mut desk.visual, "current-reader-body");
        for selector in ["queue-pending-0", "queue-cancel-first-0"] {
            let rect = super::transcript_review_checks::bounds(&mut desk.visual, selector);
            assert!(
                rect.left() >= reader.left() - gpui::px(1.)
                    && rect.right() <= reader.right() + gpui::px(1.),
                "{width}: {selector} {rect:?} leaves {reader:?}"
            );
        }
    }
    desk.visual
        .simulate_resize(gpui::size(gpui::px(1100.), gpui::px(1800.)));

    // Queue admission advances to the next turn's choices while the first is held.
    wait_ui(&mut desk, "second choice ready after admission", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).editing_segment.as_deref() == Some("first-1"))
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("assign-first-1-person").is_some());
    assert!(desk.visual.debug_bounds("unknown-first-1").is_some());
    click(&mut desk, "assign-first-1-person");
    wait_ui(&mut desk, "second choice queued", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view
                .status
                .as_ref()
                .is_some_and(|status| {
                    status.entries.iter().any(|entry| {
                        matches!(
                            &entry.decision,
                            SpeakerDecisionKind::Individual { segment_id, .. }
                                if segment_id == "first-1"
                        ) && entry.status == SpeakerDecisionQueueStatus::Queued
                    })
                })
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("queue-pending-1").is_some());
    wait_ui(
        &mut desk,
        "third choice ready after second admission",
        |desk| {
            desk.cx
                .update(|cx| desk.view.read(cx).editing_segment.as_deref() == Some("first-2"))
        },
    );
    click(&mut desk, "queue-cancel-first-1");
    wait_ui(&mut desk, "second choice cancelled", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view
                .status
                .as_ref()
                .is_some_and(|status| {
                    status.entries.iter().any(|entry| {
                        matches!(
                            &entry.decision,
                            SpeakerDecisionKind::Individual { segment_id, .. }
                                if segment_id == "first-1"
                        ) && entry.status == SpeakerDecisionQueueStatus::Cancelled
                    })
                })
        })
    });
    assert_eq!(
        desk.cx.update(|cx| desk.view.read(cx).status.clone()),
        "Cancelled the pending speaker choice."
    );
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("naming-note-1").is_none());

    // Open the cancelled turn again, then keep its unsaved draft and review
    // position while navigating away and back.
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, cx| {
            view.show_review_row(1);
            cx.notify();
        });
    });
    draw(&mut desk);
    click(&mut desk, "review-identify-first-1");
    desk.visual.update(|window, cx| {
        desk.view.update(cx, |view, cx| {
            view.edit_text
                .update(cx, |input, cx| input.set_value("Unsaved draft", window, cx));
            cx.notify();
        });
    });
    let before_top = desk.cx.update(|cx| {
        desk.view
            .read(cx)
            .speaker_review
            .list
            .logical_scroll_top()
            .item_ix
    });
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, cx| {
            view.navigate(Area::Speakers, cx);
            view.navigate(Area::Library, cx);
            view.library_list_only = false;
            cx.notify();
        });
    });
    wait_ui(&mut desk, "returned to the review", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.detail.is_some()
                && !view.busy()
                && view.editing_segment.as_deref() == Some("first-1")
                && view.edit_text.read(cx).value().as_ref() == "Unsaved draft"
        })
    });
    assert_eq!(
        desk.cx.update(|cx| desk
            .view
            .read(cx)
            .speaker_review
            .list
            .logical_scroll_top()
            .item_ix),
        before_top
    );
    let top_segment = |desk: &Desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            let detail = view.detail.as_ref()?;
            let index = *view
                .speaker_review
                .rows
                .get(view.speaker_review.list.logical_scroll_top().item_ix)?;
            detail.segments.get(index).map(|segment| segment.id.clone())
        })
    };
    assert_eq!(top_segment(&desk).as_deref(), Some("first-0"));

    // Completion refreshes current detail and confirms only the first choice.
    desk.voices.release();
    wait_ui(&mut desk, "first choice confirmed", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view.settled()
                && view.detail.as_ref().is_some_and(|detail| {
                    detail.corrections.iter().any(|correction| {
                        correction.segment_id == "first-0"
                            && correction.profile_id.as_deref() == Some(PERSON)
                    }) && detail
                        .corrections
                        .iter()
                        .all(|correction| correction.segment_id != "first-1")
                })
        })
    });
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert_eq!(view.editing_segment.as_deref(), Some("first-1"));
        assert_eq!(view.edit_text.read(cx).value().as_ref(), "Unsaved draft");
        assert!(
            view.speaker_queue_view
                .status
                .as_ref()
                .is_some_and(|status| {
                    status.entries.iter().any(|entry| {
                        matches!(
                            &entry.decision,
                            SpeakerDecisionKind::Individual { segment_id, .. }
                                if segment_id == "first-0"
                        ) && entry.status == SpeakerDecisionQueueStatus::Settled
                    })
                })
        );
    });
    // The confirmed row left To review, and the next turn stays at the top.
    assert_eq!(top_segment(&desk).as_deref(), Some("first-1"));
    click(&mut desk, "review-more-filters");
    click(&mut desk, "review-filter-confirmed");
    draw(&mut desk);
    assert!(
        desk.visual
            .debug_bounds("review-state-0-Confirmed")
            .is_some()
    );
    assert!(desk.visual.debug_bounds("queue-outcome-0").is_some());
    for width in [560., 1100.] {
        desk.visual
            .simulate_resize(gpui::size(gpui::px(width), gpui::px(900.)));
        draw(&mut desk);
        let reader =
            super::transcript_review_checks::bounds(&mut desk.visual, "current-reader-body");
        let rect = super::transcript_review_checks::bounds(&mut desk.visual, "queue-outcome-0");
        assert!(
            rect.left() >= reader.left() - gpui::px(1.)
                && rect.right() <= reader.right() + gpui::px(1.),
            "{width}: confirmed note {rect:?} leaves {reader:?}"
        );
    }
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn speaker_review_continuous_choices_admit_fifty_while_first_job_is_held() {
    exercise_continuous_review(&[7, 19, 31, 43, 49]);
}

#[test]
fn continuous_review_teaches_fifty_names_without_waiting_for_inference() {
    exercise_continuous_review(&[]);
}

fn exercise_continuous_review(unknown_rows: &[usize]) {
    let mut desk = launch_desk(true, false);
    wait_ui(&mut desk, "many-turn recording row", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).records.iter().any(|row| row.id == MANY))
    });
    click(&mut desk, "recording-row:queue-many");
    wait_ui(&mut desk, "many-turn recording ready", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == MANY && detail.segments.len() == 80)
                && !view.busy()
                && view.speaker_queue_view.settled()
                && view.speaker_eligibility_settled()
        })
    });
    click(&mut desk, "speaker-review-view");
    wait_ui(&mut desk, "review queue built", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.showing_review() && view.speaker_review.rows.len() == 80
        })
    });

    desk.voices.hold_next();
    click(&mut desk, "review-identify-many-00");
    let mut timings = Vec::new();
    for i in 0..50usize {
        let id = format!("many-{i:02}");
        if i == 0 {
            wait_ui(&mut desk, "first editor open", |desk| {
                desk.cx
                    .update(|cx| desk.view.read(cx).editing_segment.as_deref() == Some("many-00"))
            });
        } else {
            wait_ui(&mut desk, "next choice ready after admission", |desk| {
                desk.cx
                    .update(|cx| desk.view.read(cx).editing_segment.as_deref() == Some(id.as_str()))
            });
        }
        assert_review_choices_ready(&mut desk, &id, i > 0);
        let choice = if unknown_rows.contains(&i) {
            format!("unknown-{id}")
        } else {
            format!("assign-{id}-person")
        };
        let started = Instant::now();
        click_dynamic(&mut desk, &choice);
        if i == 0 {
            desk.runtime
                .block_on(async {
                    tokio::time::timeout(WAIT, desk.voices.entered.notified()).await
                })
                .expect("first extraction was not held");
        }
        let next_id = format!("many-{:02}", i + 1);
        wait_ui(&mut desk, "admission advances to next turn", |desk| {
            desk.cx.update(|cx| {
                desk.view.read(cx).editing_segment.as_deref() == Some(next_id.as_str())
            })
        });
        assert_review_choices_ready(&mut desk, &next_id, true);
        timings.push(started.elapsed());
    }
    timings.sort();
    eprintln!(
        "50 clicks to next controls, median {:?}, p95 {:?}, max {:?}",
        timings[24], timings[47], timings[49]
    );

    // All fifty distinct choices are durable while the first inference is held.
    let entries = desk
        .runtime
        .block_on(desk.store.speaker_decision_queue(MANY))
        .unwrap();
    assert_eq!(entries.len(), 50);
    assert_eq!(
        desk.voices.calls.load(Ordering::SeqCst),
        1,
        "only the held first job should reach inference"
    );
    assert_eq!(desk.voices.completed.load(Ordering::SeqCst), 0);
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.status == SpeakerDecisionQueueStatus::Claimed)
            .count(),
        1
    );
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.status == SpeakerDecisionQueueStatus::Queued)
            .count(),
        49
    );
    let mut admitted = std::collections::HashSet::new();
    for entry in &entries {
        let SpeakerDecisionKind::Individual {
            segment_id,
            profile_id,
        } = &entry.decision
        else {
            panic!("continuous review should admit only individual choices");
        };
        assert!(
            admitted.insert(segment_id.clone()),
            "duplicate {segment_id}"
        );
        let number: usize = segment_id.strip_prefix("many-").unwrap().parse().unwrap();
        assert!(number < 50);
        if unknown_rows.contains(&number) {
            assert_eq!(profile_id.as_deref(), None, "{segment_id}");
        } else {
            assert_eq!(profile_id.as_deref(), Some(PERSON), "{segment_id}");
        }
    }
    let before = desk
        .runtime
        .block_on(desk.store.detail(MANY))
        .unwrap()
        .unwrap();
    assert!(
        before.corrections.is_empty(),
        "held choices must not look saved"
    );

    desk.voices.release();
    wait_for_within(
        &desk,
        Duration::from_secs(30),
        "all fifty choices saved",
        || {
            let rows = desk
                .runtime
                .block_on(desk.store.speaker_decision_queue(MANY))
                .unwrap();
            rows.len() == 50
                && rows
                    .iter()
                    .all(|entry| entry.status == SpeakerDecisionQueueStatus::Settled)
        },
    );
    wait_ui(&mut desk, "review reflects saved outcomes", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view.settled()
                && view.detail.as_ref().is_some_and(|detail| {
                    detail.recording.id == MANY && detail.corrections.len() == 50
                })
        })
    });
    let detail = desk
        .runtime
        .block_on(desk.store.detail(MANY))
        .unwrap()
        .unwrap();
    assert_eq!(detail.corrections.len(), 50);
    for i in 0..50usize {
        let segment = format!("many-{i:02}");
        let correction = detail
            .corrections
            .iter()
            .find(|correction| correction.segment_id == segment)
            .unwrap_or_else(|| panic!("missing saved outcome for {segment}"));
        if unknown_rows.contains(&i) {
            assert_eq!(correction.action, "unknown", "{segment}");
            assert_eq!(correction.profile_id.as_deref(), None, "{segment}");
        } else {
            assert_eq!(correction.action, "assign", "{segment}");
            assert_eq!(correction.profile_id.as_deref(), Some(PERSON), "{segment}");
        }
    }
    assert!(
        detail
            .corrections
            .iter()
            .all(|correction| correction.segment_id != "many-50"),
        "the ready next turn was not itself chosen"
    );
    let examples = desk
        .runtime
        .block_on(desk.store.examples(Some(PERSON)))
        .unwrap();
    assert_eq!(
        examples.iter().filter(|e| e.recording_id == MANY).count(),
        50 - unknown_rows.len()
    );
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn continuous_review_skips_pending_group_members_and_does_not_offer_duplicate_choices() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    click(&mut desk, "review-select-first-1");
    click(&mut desk, "review-select-first-2");
    click(&mut desk, "review-selection");
    desk.voices.hold_next();
    click(&mut desk, "batch-person-person");
    let commit = format!(
        "batch-commit-{}",
        desk.cx
            .update(|cx| desk.view.read(cx).batch_naming.armed_choice().unwrap())
    );
    click_dynamic(&mut desk, &commit);
    wait_ui(&mut desk, "group decision admitted", |desk| {
        desk.cx
            .update(|cx| !desk.view.read(cx).batch_naming.tracked_ids().is_empty())
    });
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("group extraction was not held");
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("batch-pending").is_some());
    for id in ["first-1", "first-2"] {
        assert!(
            desk.visual
                .debug_bounds(Box::leak(format!("review-identify-{id}").into_boxed_str()))
                .is_none(),
            "pending group member {id} must not offer individual choices"
        );
    }

    // Back in the queue, pending group rows are not offered or auto-advanced
    // into; the next free turn receives the individual choice.
    click(&mut desk, "review-back-to-queue");
    wait_ui(&mut desk, "full review queue", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).speaker_review.rows.len() == 5)
    });
    draw(&mut desk);
    for id in ["first-1", "first-2"] {
        assert!(
            desk.visual
                .debug_bounds(Box::leak(format!("review-identify-{id}").into_boxed_str()))
                .is_none(),
            "pending group member {id} must not offer Identify speaker"
        );
    }
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    wait_ui(&mut desk, "individual choice skips pending group", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).editing_segment.as_deref() == Some("first-3"))
    });
    assert_review_choices_ready(&mut desk, "first-3", true);

    desk.voices.release();
    wait_ui(&mut desk, "group and individual choices saved", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view.settled()
                && view.detail.as_ref().is_some_and(|detail| {
                    ["first-0", "first-1", "first-2"].iter().all(|id| {
                        detail
                            .corrections
                            .iter()
                            .any(|correction| correction.segment_id == *id)
                    }) && detail
                        .corrections
                        .iter()
                        .all(|correction| correction.segment_id != "first-3")
                })
        })
    });
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn continuous_review_keeps_an_unsaved_draft_open_after_choice_admission() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    click(&mut desk, "review-identify-first-0");
    desk.visual.update(|window, cx| {
        desk.view.update(cx, |view, cx| {
            view.edit_text
                .update(cx, |input, cx| input.set_value("Unsaved draft", window, cx));
            cx.notify();
        });
    });
    click(&mut desk, "assign-first-0-person");
    wait_ui(&mut desk, "choice admitted behind draft", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view.settled()
                && view.detail.as_ref().is_some_and(|detail| {
                    detail.corrections.iter().any(|correction| {
                        correction.segment_id == "first-0"
                            && correction.profile_id.as_deref() == Some(PERSON)
                    })
                })
        })
    });
    draw(&mut desk);
    let (editing, draft) = desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        (
            view.editing_segment.clone(),
            view.edit_text.read(cx).value().to_string(),
        )
    });
    assert_eq!(editing.as_deref(), Some("first-0"));
    assert_eq!(draft, "Unsaved draft");
    assert!(desk.visual.debug_bounds("assign-first-1-person").is_none());
    assert!(desk.visual.debug_bounds("unknown-first-1").is_none());
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn segments_choices_cancel_pending_and_confirm_unknown_through_the_queue() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    click(&mut desk, "edit-segment-first-0");

    // A real UI click can submit a speaker choice while segment playback is held.
    // TEST_VOICE replaces the audition player only. Exercise the segment
    // service over this same library with a controllable playback adapter.
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, _| {
            view.playback = Arc::new(crate::PlaybackService::new(
                desk.store.clone(),
                desk.voices.clone(),
            ));
        });
    });
    desk.voices.hold_playback.store(true, Ordering::SeqCst);
    click(&mut desk, "play-segment-first-0");
    desk.runtime.block_on(async {
        tokio::time::timeout(WAIT, desk.voices.playback_entered.notified())
            .await
            .expect("segment playback was not held");
    });
    desk.voices.hold_next();
    click(&mut desk, "assign-first-0-person");
    wait_ui(&mut desk, "choice submitted during playback", |desk| {
        desk.cx.update(|cx| {
            desk.view.read(cx).speaker_queue_view.status.as_ref().is_some_and(|status| {
                status.entries.iter().any(|entry| {
                    matches!(&entry.decision, SpeakerDecisionKind::Individual { segment_id, profile_id }
                        if segment_id == "first-0" && profile_id.as_deref() == Some(PERSON))
                        && matches!(entry.status, SpeakerDecisionQueueStatus::Claimed | SpeakerDecisionQueueStatus::Queued)
                })
            })
        })
    });
    desk.runtime.block_on(async {
        tokio::time::timeout(WAIT, desk.voices.entered.notified())
            .await
            .expect("speaker extraction was not held after playback click");
    });
    desk.voices.playback_resume.notify_one();
    wait_ui(&mut desk, "segment playback finished", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).playback_abort.is_none())
    });

    // Cancel that same submitted choice while its extraction is held.
    wait_ui(&mut desk, "segments pending note", |desk| {
        desk.cx.update(|cx| {
            desk.view
                .read(cx)
                .speaker_queue_view
                .status
                .as_ref()
                .is_some_and(|status| {
                    status.entries.iter().any(|entry| {
                        matches!(
                            &entry.decision,
                            SpeakerDecisionKind::Individual { segment_id, .. }
                                if segment_id == "first-0"
                        ) && entry.status == SpeakerDecisionQueueStatus::Claimed
                    })
                })
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("queue-pending-0").is_some());
    click(&mut desk, "queue-cancel-first-0");
    wait_ui(&mut desk, "segments cancellation", |desk| {
        desk.cx.update(|cx| {
            desk.view
                .read(cx)
                .speaker_queue_view
                .status
                .as_ref()
                .is_some_and(|status| {
                    status.entries.iter().any(|entry| {
                        matches!(
                            &entry.decision,
                            SpeakerDecisionKind::Individual { segment_id, .. }
                                if segment_id == "first-0"
                        ) && entry.status == SpeakerDecisionQueueStatus::Cancelled
                    })
                })
        })
    });
    desk.voices.release();
    let detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    assert!(detail.corrections.is_empty());

    // Unknown uses the same durable controller and leaves the editor open.
    click(&mut desk, "unknown-first-0");
    wait_ui(&mut desk, "unknown confirmed", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view.settled()
                && view.detail.as_ref().is_some_and(|detail| {
                    detail.corrections.iter().any(|correction| {
                        correction.segment_id == "first-0" && correction.action == "unknown"
                    })
                })
        })
    });
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert_eq!(view.editing_segment.as_deref(), Some("first-0"));
        assert!(
            view.speaker_queue_view
                .status
                .as_ref()
                .is_some_and(|status| {
                    let entries: Vec<_> = status
                        .entries
                        .iter()
                        .filter(|entry| {
                            matches!(
                                &entry.decision,
                                SpeakerDecisionKind::Individual { segment_id, .. }
                                    if segment_id == "first-0"
                            )
                        })
                        .collect();
                    entries.len() == 2
                        && entries[0].status == SpeakerDecisionQueueStatus::Cancelled
                        && entries[1].status == SpeakerDecisionQueueStatus::Settled
                })
        );
    });
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn switching_recordings_evicts_old_status_until_the_old_recording_is_opened_again() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    desk.voices.hold_next();
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first extraction was not held");
    wait_ui(&mut desk, "first claimed", |desk| {
        desk.cx.update(|cx| {
            desk.view
                .read(cx)
                .speaker_queue_view
                .status
                .as_ref()
                .is_some_and(|status| status.count(SpeakerDecisionQueueStatus::Claimed) == 1)
        })
    });

    // Open the second recording while the first decision is still held.
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, cx| {
            view.navigate(Area::Library, cx);
            view.library_list_only = false;
            view.open_recording(SECOND.into(), cx);
        });
    });
    wait_ui(&mut desk, "second recording current", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == SECOND)
                && !view.busy()
                && view.speaker_queue_view.settled()
                && view.speaker_queue_view.recording.as_deref() == Some(SECOND)
        })
    });
    assert!(controller(&desk).snapshot(FIRST).is_none());
    assert!(desk.cx.update(|cx| {
        desk.view
            .read(cx)
            .speaker_queue_view
            .status
            .as_ref()
            .is_some_and(|status| status.recording_id == SECOND && status.entries.is_empty())
    }));

    // The first completes in the background without appearing on the second.
    desk.voices.release();
    wait_for(&desk, "first durable correction", || {
        let detail = desk
            .runtime
            .block_on(desk.store.detail(FIRST))
            .unwrap()
            .unwrap();
        detail
            .corrections
            .iter()
            .any(|correction| correction.segment_id == "first-0")
    });
    wait_ui(&mut desk, "second unaffected status", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view.recording.as_deref() == Some(SECOND)
                && view
                    .speaker_queue_view
                    .status
                    .as_ref()
                    .is_some_and(|status| {
                        status.recording_id == SECOND && status.entries.is_empty()
                    })
        })
    });
    assert!(controller(&desk).snapshot(FIRST).is_none());

    // Reopening the first refreshes its durable completed row.
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, cx| {
            view.open_recording(FIRST.into(), cx);
        });
    });
    wait_ui(&mut desk, "first status restored", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == FIRST)
                && view.speaker_queue_view.settled()
                && view
                    .speaker_queue_view
                    .status
                    .as_ref()
                    .is_some_and(|status| {
                        status.recording_id == FIRST
                            && status
                                .entries
                                .iter()
                                .any(|entry| entry.status == SpeakerDecisionQueueStatus::Settled)
                    })
        })
    });
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

fn fail_first_individual(desk: &mut Desk) {
    click(desk, "edit-segment-first-0");
    desk.voices.fail_next.store(true, Ordering::SeqCst);
    click(desk, "assign-first-0-person");
    wait_ui(desk, "failed first choice", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view.settled()
                && view.speaker_queue_view.status.as_ref().is_some_and(|status| {
                    status.entries.iter().any(|entry| {
                        matches!(
                            &entry.decision,
                            SpeakerDecisionKind::Individual { segment_id, .. }
                                if segment_id == "first-0"
                        ) && matches!(
                            entry.outcome,
                            Some(jesinia_application::speakers::SpeakerDecisionOutcome::Failed { .. })
                        )
                    })
                })
        })
    });
    draw(desk);
    assert!(desk.visual.debug_bounds("retry-queue-first-0").is_some());
}

fn write_later_unknown(desk: &Desk) {
    let speakers = desk.cx.update(|cx| desk.view.read(cx).speakers.clone());
    desk.runtime
        .block_on(speakers.correct(CorrectSegmentInput {
            segment_id: "first-0".into(),
            profile_id: None,
            text: None,
            action: "unknown".into(),
        }))
        .unwrap();
}

#[test]
fn failed_retry_is_suppressed_after_a_later_manual_decision() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    fail_first_individual(&mut desk);
    write_later_unknown(&desk);
    let library = desk.cx.update(|cx| desk.view.read(cx).library.clone());
    let detail = desk.runtime.block_on(library.show(FIRST)).unwrap();
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, cx| {
            view.receive_detail(crate::reader::Document::new(detail));
            view.speaker_evidence_changed(cx);
            cx.notify();
        })
    });
    wait_ui(&mut desk, "later decision shown", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.detail.as_ref().is_some_and(|detail| {
                detail.corrections.iter().any(|correction| {
                    correction.segment_id == "first-0" && correction.action == "unknown"
                })
            })
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("naming-note-0").is_none());
    assert!(desk.visual.debug_bounds("retry-queue-first-0").is_none());
    let note = desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.detail
            .as_ref()
            .and_then(|detail| view.queue_note_text(detail, "first-0"))
    });
    assert!(note.is_none());
    let rows = desk
        .runtime
        .block_on(desk.store.speaker_decision_queue(FIRST))
        .unwrap();
    assert_eq!(rows.len(), 1, "suppression must not enqueue a retry");
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn mid_click_later_decision_prevents_stale_retry_from_overwriting_it() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    fail_first_individual(&mut desk);

    // The later decision lands after the retry button was drawn, before click.
    write_later_unknown(&desk);
    assert!(desk.visual.debug_bounds("retry-queue-first-0").is_some());
    click(&mut desk, "retry-queue-first-0");
    wait_ui(&mut desk, "stale retry refused", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.detail.as_ref().is_some_and(|detail| {
                detail.corrections.iter().any(|correction| {
                    correction.segment_id == "first-0" && correction.action == "unknown"
                })
            }) && view
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("was not retried"))
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("retry-queue-first-0").is_none());
    assert!(desk.visual.debug_bounds("naming-note-0").is_none());
    let rows = desk
        .runtime
        .block_on(desk.store.speaker_decision_queue(FIRST))
        .unwrap();
    assert_eq!(rows.len(), 1, "stale retry must not reach the queue");
    let detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    let correction = detail
        .corrections
        .iter()
        .find(|correction| correction.segment_id == "first-0")
        .unwrap();
    assert_eq!(correction.action, "unknown");
    assert_eq!(correction.profile_id, None);
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn retry_keeps_original_evidence_and_conflicts_if_turn_changes_during_execution() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    fail_first_individual(&mut desk);
    desk.voices.hold_next();
    click(&mut desk, "retry-queue-first-0");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("retry extraction was not held");
    let rows = desk
        .runtime
        .block_on(desk.store.speaker_decision_queue(FIRST))
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(matches!(
        rows[0].outcome,
        Some(jesinia_application::speakers::SpeakerDecisionOutcome::Failed { .. })
    ));
    assert_eq!(rows[1].status, SpeakerDecisionQueueStatus::Claimed);
    assert_eq!(rows[1].evidence, rows[0].evidence);
    assert_eq!(rows[1].decision, rows[0].decision);

    write_later_unknown(&desk);
    desk.voices.release();
    wait_for(&desk, "retry conflicts without overwriting", || {
        let rows = desk
            .runtime
            .block_on(desk.store.speaker_decision_queue(FIRST))
            .unwrap();
        rows.len() == 2
            && rows[1].status == SpeakerDecisionQueueStatus::Settled
            && matches!(
                rows[1].outcome,
                Some(jesinia_application::speakers::SpeakerDecisionOutcome::Conflict { .. })
            )
    });
    let detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    let correction = detail
        .corrections
        .iter()
        .find(|correction| correction.segment_id == "first-0")
        .unwrap();
    assert_eq!(correction.action, "unknown");
    assert_eq!(correction.profile_id, None);
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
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
    let first_id =
        match enqueue_individual(&desk, &controller, &first_detail, "first-0", Some(PERSON))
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
    let extra_id =
        match enqueue_individual(&desk, &controller, &first_detail, "first-3", Some(PERSON))
            .unwrap()
        {
            EnqueueSpeakerDecisionOutcome::Enqueued(entry) => entry.id,
            EnqueueSpeakerDecisionOutcome::Duplicate(_) => panic!("extra decision duplicated"),
        };
    let cancelled_id =
        match enqueue_individual(&desk, &controller, &first_detail, "first-4", Some(PERSON))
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
fn queue_failure_in_segments_is_actionable_and_can_be_retried_by_click() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    click(&mut desk, "edit-segment-first-0");
    desk.voices.fail_next.store(true, Ordering::SeqCst);
    click(&mut desk, "assign-first-0-person");
    wait_ui(&mut desk, "actionable failure note", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view.settled()
                && view.speaker_queue_view.status.as_ref().is_some_and(|status| {
                    status.entries.iter().any(|entry| {
                        matches!(
                            &entry.decision,
                            SpeakerDecisionKind::Individual { segment_id, .. }
                                if segment_id == "first-0"
                        ) && matches!(
                            entry.outcome,
                            Some(jesinia_application::speakers::SpeakerDecisionOutcome::Failed { .. })
                        )
                    })
                })
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("queue-outcome-0").is_some());
    assert!(desk.visual.debug_bounds("retry-queue-first-0").is_some());
    for width in [560., 1100.] {
        desk.visual
            .simulate_resize(gpui::size(gpui::px(width), gpui::px(900.)));
        draw(&mut desk);
        let reader =
            super::transcript_review_checks::bounds(&mut desk.visual, "current-reader-body");
        for selector in ["naming-note-0", "retry-queue-first-0"] {
            let rect = super::transcript_review_checks::bounds(&mut desk.visual, selector);
            assert!(
                rect.left() >= reader.left() - gpui::px(1.)
                    && rect.right() <= reader.right() + gpui::px(1.),
                "{width}: {selector} {rect:?} leaves {reader:?}"
            );
        }
    }
    desk.visual
        .simulate_resize(gpui::size(gpui::px(1100.), gpui::px(1800.)));
    let note = desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.detail
            .as_ref()
            .and_then(|detail| view.queue_note_text(detail, "first-0"))
            .unwrap()
    });
    assert!(note.contains("Not saved"));
    assert!(note.contains("Voice teaching didn't finish"));
    click(&mut desk, "retry-queue-first-0");
    wait_ui(&mut desk, "retry confirms the name", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view.settled()
                && view.detail.as_ref().is_some_and(|detail| {
                    detail.corrections.iter().any(|correction| {
                        correction.segment_id == "first-0"
                            && correction.profile_id.as_deref() == Some(PERSON)
                    })
                })
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("retry-queue-first-0").is_none());
    assert!(desk.visual.debug_bounds("queue-outcome-0").is_some());
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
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
fn speaker_review_click_can_cancel_held_suggestion_while_second_choice_queues() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    let candidates = rematch_candidates(&desk, SECOND);
    assert!(candidates.len() >= 2, "fixture needs two suggestions");
    open_second_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    wait_ui(&mut desk, "both candidates available", |desk| {
        desk.visual
            .debug_bounds("review-confirm-second-1")
            .is_some()
    });
    click(&mut desk, "review-filter-suggested");
    wait_ui(&mut desk, "suggested rows", |desk| {
        desk.visual
            .debug_bounds("review-confirm-second-0")
            .is_some()
    });
    desk.voices.hold_next();
    click(&mut desk, "review-confirm-second-0");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("clicked suggestion extraction was not held");
    wait_ui(&mut desk, "clicked suggestion claimed", |desk| {
        desk.cx.update(|cx| {
            desk.view
                .read(cx)
                .speaker_queue_view
                .status
                .as_ref()
                .is_some_and(|status| {
                    status.entries.iter().any(|entry| {
                        matches!(&entry.decision, SpeakerDecisionKind::Suggestion { candidate, .. }
                        if candidate.segment_id == candidates[0].segment_id)
                            && entry.status == SpeakerDecisionQueueStatus::Claimed
                    })
                })
        })
    });
    assert!(desk.visual.debug_bounds("queue-cancel-second-0").is_some());

    click(&mut desk, "review-confirm-second-1");
    wait_ui(&mut desk, "second clicked suggestion queued", |desk| {
        desk.cx.update(|cx| {
            desk.view
                .read(cx)
                .speaker_queue_view
                .status
                .as_ref()
                .is_some_and(|status| {
                    status.entries.iter().any(|entry| {
                        matches!(&entry.decision, SpeakerDecisionKind::Suggestion { candidate, .. }
                        if candidate.segment_id == candidates[1].segment_id)
                            && entry.status == SpeakerDecisionQueueStatus::Queued
                    })
                })
        })
    });
    click(&mut desk, "queue-cancel-second-0");
    wait_ui(&mut desk, "only first suggestion cancelled", |desk| {
        desk.cx.update(|cx| {
            desk.view
                .read(cx)
                .speaker_queue_view
                .status
                .as_ref()
                .is_some_and(|status| {
                    status.entries.iter().any(|entry| {
                        matches!(&entry.decision, SpeakerDecisionKind::Suggestion { candidate, .. }
                        if candidate.segment_id == candidates[0].segment_id)
                            && entry.status == SpeakerDecisionQueueStatus::Cancelled
                    }) && status.entries.iter().any(|entry| {
                        matches!(&entry.decision, SpeakerDecisionKind::Suggestion { candidate, .. }
                        if candidate.segment_id == candidates[1].segment_id)
                            && entry.status == SpeakerDecisionQueueStatus::Queued
                    })
                })
        })
    });
    desk.voices.release();
    wait_ui(&mut desk, "second suggestion settles", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).speaker_queue_view.settled())
    });
    let detail = desk
        .runtime
        .block_on(desk.store.detail(SECOND))
        .unwrap()
        .unwrap();
    assert!(detail.corrections.iter().any(|correction| {
        correction.segment_id == candidates[1].segment_id
            && correction.profile_id.as_deref() == Some(PERSON)
    }));
    assert!(
        !detail
            .corrections
            .iter()
            .any(|correction| { correction.segment_id == candidates[0].segment_id })
    );
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn recording_status_refresh_guards_stale_generations_and_evicts_old_meetings() {
    let desk = launch_desk(false, false);
    let controller = controller(&desk);
    let mut updates = controller.subscribe();
    let old = controller.watch_recording(FIRST);
    let new = controller.watch_recording(FIRST);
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

    let late_first = controller.watch_recording(FIRST);
    let second_ticket = controller.watch_recording(SECOND);
    assert_eq!(controller.snapshot(FIRST), None, "old snapshot was evicted");
    assert_eq!(
        desk.runtime
            .block_on(controller.read_refresh(late_first))
            .unwrap(),
        QueueRefresh::Stale,
        "late first refresh must not resurrect it"
    );
    assert_eq!(
        desk.runtime
            .block_on(controller.refresh_recording(FIRST))
            .unwrap(),
        QueueRefresh::Stale,
        "unwatched recording must not be reread"
    );
    assert_eq!(controller.snapshot(FIRST), None);
    let QueueRefresh::Current(second) = desk
        .runtime
        .block_on(controller.read_refresh(second_ticket))
        .unwrap()
    else {
        panic!("second recording refresh was stale");
    };
    assert_eq!(second.recording_id, SECOND);
    assert!(controller.snapshot(FIRST).is_none());
    assert_eq!(controller.snapshot(SECOND), Some(second));
    assert!(updates.try_recv().unwrap().recording_id == SECOND);
    desk.runtime.block_on(controller.shutdown()).unwrap();
}

#[test]
fn idle_and_lag_refresh_only_the_watched_recording() {
    let desk = launch_desk(false, false);
    let controller = controller(&desk);
    let first = refresh(&desk, &controller, FIRST);
    assert_eq!(first.recording_id, FIRST);
    let other = desk
        .runtime
        .block_on(desk.store.detail(SECOND))
        .unwrap()
        .unwrap();
    refresh(&desk, &controller, SECOND);
    let _ = controller.take_refresh_log();
    let item = controller
        .prepare_individual(&other, "second-0", None)
        .unwrap();
    desk.runtime
        .block_on(controller.enqueue_prepared(item))
        .unwrap();
    wait_for(&desk, "second row settles", || {
        controller.snapshot(SECOND).is_some_and(|status| {
            status.entries.len() == 1
                && status.entries[0].status == SpeakerDecisionQueueStatus::Settled
        })
    });
    wait_for(&desk, "idle event handled", || controller.idle_events() > 0);
    let log = controller.take_refresh_log();
    assert!(
        log.iter().all(|recording| recording == SECOND),
        "idle reread an old meeting: {log:?}"
    );
    assert!(controller.snapshot(FIRST).is_none());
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
    enqueue_individual(&desk, &controller, &detail, "many-00", None).unwrap();
    desk.runtime
        .block_on(async {
            tokio::time::timeout(WAIT, controller.wait_runner_events_paused()).await
        })
        .expect("event watcher did not pause");
    for i in 1..80 {
        enqueue_individual(&desk, &controller, &detail, &format!("many-{i:02}"), None).unwrap();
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

fn queue_rows(desk: &Desk) -> Vec<SpeakerDecisionQueueEntry> {
    desk.runtime
        .block_on(desk.store.speaker_decision_queue(FIRST))
        .unwrap()
}

#[test]
fn genuine_desktop_shutdown_relaunch_recovers_groups_waits_for_rematch_and_avoids_duplicates() {
    let mut first = launch_relaunchable_desk();
    let fixture = first.fixture.clone();
    open_first_review(&mut first);

    // Hold the first claimed choice during inference, then queue two disjoint
    // groups behind it through the real batch controls.
    first.voices.hold_next();
    click(&mut first, "review-identify-first-0");
    click(&mut first, "assign-first-0-person");
    first
        .runtime
        .block_on(async { tokio::time::timeout(WAIT, first.voices.entered.notified()).await })
        .expect("first extraction was not held");
    wait_ui(&mut first, "first choice claimed", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).queue_progress_text(FIRST))
            .as_deref()
            == Some("1 working")
    });

    click(&mut first, "review-select-first-1");
    click(&mut first, "review-select-first-2");
    click(&mut first, "review-selection");
    let commit = batch_commit(&mut first);
    click(&mut first, commit);
    wait_ui(&mut first, "first group queued", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).queue_progress_text(FIRST))
            .as_deref()
            == Some("1 queued · 1 working")
    });
    click(&mut first, "review-clear-selection");
    click(&mut first, "review-select-first-3");
    click(&mut first, "review-select-first-4");
    click(&mut first, "review-selection");
    let commit = batch_commit(&mut first);
    click(&mut first, commit);
    wait_ui(&mut first, "second group queued", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).queue_progress_text(FIRST))
            .as_deref()
            == Some("2 queued · 1 working")
    });
    click(&mut first, "review-back-to-queue");
    draw(&mut first);
    let before = queue_rows(&first);
    assert_eq!(before.len(), 3);
    assert_eq!(before[0].status, SpeakerDecisionQueueStatus::Claimed);
    assert_eq!(before[1].status, SpeakerDecisionQueueStatus::Queued);
    assert_eq!(before[2].status, SpeakerDecisionQueueStatus::Queued);
    assert!(matches!(
        before[1].decision,
        SpeakerDecisionKind::SelectedGroup { .. }
    ));
    assert!(matches!(
        before[2].decision,
        SpeakerDecisionKind::SelectedGroup { .. }
    ));
    let ids: Vec<String> = before.iter().map(|entry| entry.id.clone()).collect();

    // Request a comparison while work is pending, then quit. Shutdown must
    // wait for the held job, stop claiming, and leave both queued groups.
    for _ in 0..2 {
        click(&mut first, "rematch-start");
    }
    assert!(first.cx.update(|cx| {
        let view = first.view.read(cx);
        view.rematch.requested.contains(FIRST) && view.rematch.running.is_none()
    }));
    window_action(&first.cx, Control::Quit);
    first.cx.run_until_parked();
    assert!(first.cx.update(|cx| {
        let view = first.view.read(cx);
        view.queue_shutdown_started
            && !view.queue_shutdown_complete
            && view.quit.draining()
            && view.rematch.requested.is_empty()
    }));
    assert_eq!(queue_rows(&first), before);

    first.voices.release();
    wait_for(
        &first,
        "desktop shutdown completes after active work",
        || {
            first.cx.update(|cx| {
                let view = first.view.read(cx);
                view.queue_shutdown_complete && view.quit.phase == QuitPhase::Exiting
            })
        },
    );
    let after_shutdown = queue_rows(&first);
    assert_eq!(
        after_shutdown
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ids.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(
        after_shutdown[0].status,
        SpeakerDecisionQueueStatus::Settled
    );
    assert!(matches!(
        after_shutdown[0].outcome,
        Some(SpeakerDecisionOutcome::Applied { .. })
    ));
    assert_eq!(after_shutdown[0].attempts, 1);
    for group in &after_shutdown[1..] {
        assert_eq!(group.status, SpeakerDecisionQueueStatus::Queued);
        assert_eq!(group.attempts, 0);
        assert!(group.claim.is_none());
    }
    let first_detail = first
        .runtime
        .block_on(first.store.detail(FIRST))
        .unwrap()
        .unwrap();
    assert_eq!(first_detail.corrections.len(), 1);
    assert_eq!(first_detail.corrections[0].segment_id, "first-0");
    assert!(saved_passes(&first, FIRST).is_empty());
    drop(first);

    // Reopen a fresh desktop over the same library. The first recovered group
    // is held while a comparison is requested repeatedly.
    let mut second = relaunch_desk(&fixture, true);
    wait_for(&second, "first recovered group claimed", || {
        let rows = queue_rows(&second);
        rows.len() == 3
            && rows[0].status == SpeakerDecisionQueueStatus::Settled
            && rows[1].status == SpeakerDecisionQueueStatus::Claimed
            && rows[1].attempts == 1
            && rows[2].status == SpeakerDecisionQueueStatus::Queued
    });
    second
        .runtime
        .block_on(async { tokio::time::timeout(WAIT, second.voices.entered.notified()).await })
        .expect("recovered group extraction was not held");
    open_first_review_while_queue_pending(&mut second);
    wait_ui(&mut second, "recovered queue summary", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).queue_progress_text(FIRST))
            .as_deref()
            == Some("1 queued · 1 working · 1 saved")
    });
    // Re-submitting the same group after relaunch resolves to the existing
    // durable row instead of inserting a duplicate.
    let recovered_detail = second
        .runtime
        .block_on(second.store.detail(FIRST))
        .unwrap()
        .unwrap();
    let duplicate = second
        .runtime
        .block_on(controller(&second).enqueue_group(
            &recovered_detail,
            PERSON.into(),
            vec!["first-1".into(), "first-2".into()],
        ))
        .unwrap();
    assert!(matches!(
        duplicate,
        EnqueueSpeakerDecisionOutcome::Duplicate(entry) if entry.id == ids[1]
    ));
    assert_eq!(queue_rows(&second).len(), 3);
    for _ in 0..3 {
        click(&mut second, "rematch-start");
    }
    draw(&mut second);
    assert!(second.visual.debug_bounds("rematch-requested").is_some());
    assert!(second.visual.debug_bounds("rematch-cancel").is_some());
    assert!(second.cx.update(|cx| {
        let view = second.view.read(cx);
        view.rematch.running.is_none()
            && view.rematch.requested.contains(FIRST)
            && view.queue_progress_text(FIRST).as_deref() == Some("1 queued · 1 working · 1 saved")
    }));
    assert!(saved_passes(&second, FIRST).is_empty());

    // Finish both clips of the first recovered group, then hold the second
    // recovered group after it is claimed. The requested comparison remains
    // deferred across every recovered clip and job.
    second.voices.release();
    second
        .runtime
        .block_on(async { tokio::time::timeout(WAIT, second.voices.entered.notified()).await })
        .expect("first recovered group's second clip was not held");
    assert_eq!(
        queue_rows(&second)[1].status,
        SpeakerDecisionQueueStatus::Claimed
    );
    second.voices.release();
    second
        .runtime
        .block_on(async { tokio::time::timeout(WAIT, second.voices.entered.notified()).await })
        .expect("second recovered group's first clip was not held");
    wait_for(
        &second,
        "first recovered group applied and second claimed",
        || {
            let rows = queue_rows(&second);
            rows.len() == 3
                && matches!(
                    rows[1].outcome,
                    Some(SpeakerDecisionOutcome::Applied { .. })
                )
                && rows[2].status == SpeakerDecisionQueueStatus::Claimed
                && rows[2].attempts == 1
        },
    );
    wait_ui(&mut second, "second recovered group held", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.queue_progress_text(FIRST).as_deref() == Some("1 working · 2 saved")
                && view.rematch.running.is_none()
                && view.rematch.requested.contains(FIRST)
        })
    });
    draw(&mut second);
    assert!(second.visual.debug_bounds("rematch-requested").is_some());
    assert!(saved_passes(&second, FIRST).is_empty());

    // Release the second group clip by clip; its completion must not let the
    // comparison run early either.
    second.voices.release();
    second
        .runtime
        .block_on(async { tokio::time::timeout(WAIT, second.voices.entered.notified()).await })
        .expect("second recovered group's second clip was not held");
    assert!(saved_passes(&second, FIRST).is_empty());
    assert!(
        second
            .cx
            .update(|cx| second.view.read(cx).rematch.requested.contains(FIRST))
    );
    second.voices.stop_holding();
    second.voices.release();
    wait_ui(
        &mut second,
        "all recovered work and one comparison finish",
        |desk| {
            desk.cx.update(|cx| {
                let view = desk.view.read(cx);
                view.speaker_queue_view.settled()
                    && view.rematch.running.is_none()
                    && view.rematch.requested.is_empty()
                    && view.detail.as_ref().is_some_and(|detail| {
                        detail.corrections.len() == 5
                            && (0..5).all(|index| {
                                detail
                                    .corrections
                                    .iter()
                                    .filter(|correction| {
                                        correction.segment_id == format!("first-{index}")
                                            && correction.profile_id.as_deref() == Some(PERSON)
                                    })
                                    .count()
                                    == 1
                            })
                    })
            }) && saved_passes(desk, FIRST).len() == 1
        },
    );
    let after = queue_rows(&second);
    assert_eq!(
        after
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ids.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(after.len(), 3);
    for (index, entry) in after.iter().enumerate() {
        assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
        assert_eq!(entry.attempts, 1);
        assert!(entry.claim.is_none());
        let correction_ids = match &entry.outcome {
            Some(SpeakerDecisionOutcome::Applied { correction_ids }) => correction_ids,
            other => panic!("entry {index} was not applied: {other:?}"),
        };
        assert_eq!(correction_ids.len(), if index == 0 { 1 } else { 2 });
    }
    let detail = second
        .runtime
        .block_on(second.store.detail(FIRST))
        .unwrap()
        .unwrap();
    assert_eq!(detail.corrections.len(), 5);
    let examples = second
        .runtime
        .block_on(second.store.examples(Some(PERSON)))
        .unwrap();
    let example_ids: std::collections::HashSet<&str> =
        examples.iter().map(|example| example.id.as_str()).collect();
    assert_eq!(example_ids.len(), examples.len());
    let pass = saved_passes(&second, FIRST).pop().unwrap();
    let counts = pass.counts();
    assert_eq!(
        (
            counts.segments,
            counts.confirmed,
            counts.compared,
            counts.skipped
        ),
        (5, 5, 0, 0),
        "the deferred comparison must run after every recovered job"
    );
    second
        .runtime
        .block_on(controller(&second).shutdown())
        .unwrap();
}

#[test]
fn recovered_group_cancellation_blocks_late_writer_and_reconciles() {
    let mut first = launch_relaunchable_desk();
    let fixture = first.fixture.clone();
    open_first_review(&mut first);
    first.voices.hold_next();
    click(&mut first, "review-identify-first-0");
    click(&mut first, "assign-first-0-person");
    first
        .runtime
        .block_on(async { tokio::time::timeout(WAIT, first.voices.entered.notified()).await })
        .expect("first extraction was not held");
    wait_ui(&mut first, "first choice claimed", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).queue_progress_text(FIRST))
            .as_deref()
            == Some("1 working")
    });
    click(&mut first, "review-select-first-1");
    click(&mut first, "review-select-first-2");
    click(&mut first, "review-selection");
    let commit = batch_commit(&mut first);
    click(&mut first, commit);
    wait_ui(&mut first, "group queued behind held choice", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).queue_progress_text(FIRST))
            .as_deref()
            == Some("1 queued · 1 working")
    });
    let queued_group = queue_rows(&first)
        .into_iter()
        .find(|entry| entry.status == SpeakerDecisionQueueStatus::Queued)
        .expect("queued group is durable");
    let group_id = queued_group.id.clone();
    window_action(&first.cx, Control::Quit);
    first.cx.run_until_parked();
    first.voices.release();
    wait_for(&first, "desktop shutdown leaves group queued", || {
        first.cx.update(|cx| {
            let view = first.view.read(cx);
            view.queue_shutdown_complete && view.quit.phase == QuitPhase::Exiting
        })
    });
    let rows = queue_rows(&first);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].status, SpeakerDecisionQueueStatus::Settled);
    assert_eq!(rows[1].id, group_id);
    assert_eq!(rows[1].status, SpeakerDecisionQueueStatus::Queued);
    drop(first);

    // Reopen and hold the recovered group after it is claimed.
    let mut second = relaunch_desk(&fixture, true);
    wait_for(&second, "recovered group claimed", || {
        queue_rows(&second).iter().any(|entry| {
            entry.id == group_id && entry.status == SpeakerDecisionQueueStatus::Claimed
        })
    });
    second
        .runtime
        .block_on(async { tokio::time::timeout(WAIT, second.voices.entered.notified()).await })
        .expect("recovered group extraction was not held");
    open_first_review_while_queue_pending(&mut second);
    wait_ui(&mut second, "recovered group controls visible", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.queue_progress_text(FIRST).as_deref() == Some("1 working · 1 saved")
        })
    });
    draw(&mut second);
    assert!(second.visual.debug_bounds("batch-pending").is_some());
    click(
        &mut second,
        leak_selector(format!("batch-cancel-{group_id}")),
    );
    wait_for(&second, "recovered group cancelled durably", || {
        queue_rows(&second).iter().any(|entry| {
            entry.id == group_id && entry.status == SpeakerDecisionQueueStatus::Cancelled
        })
    });
    let idle_before = second
        .cx
        .update(|cx| second.view.read(cx).speaker_queue.idle_events());
    second.voices.release();
    wait_for(
        &second,
        "cancelled executor finishes without writing",
        || {
            second.cx.update(|cx| {
                let view = second.view.read(cx);
                view.speaker_queue.idle_events() > idle_before && view.speaker_queue_view.settled()
            })
        },
    );
    draw(&mut second);
    let rows = queue_rows(&second);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].status, SpeakerDecisionQueueStatus::Settled);
    assert_eq!(rows[1].id, group_id);
    assert_eq!(rows[1].status, SpeakerDecisionQueueStatus::Cancelled);
    assert_eq!(rows[1].attempts, 1);
    assert!(rows[1].claim.is_none());
    assert!(rows[1].outcome.is_none());
    let detail = second
        .runtime
        .block_on(second.store.detail(FIRST))
        .unwrap()
        .unwrap();
    assert_eq!(detail.corrections.len(), 1);
    assert_eq!(detail.corrections[0].segment_id, "first-0");
    assert!(detail.corrections.iter().all(|correction| {
        correction.segment_id != "first-1" && correction.segment_id != "first-2"
    }));
    let examples = second
        .runtime
        .block_on(second.store.examples(Some(PERSON)))
        .unwrap();
    assert!(
        examples
            .iter()
            .filter(|example| example.recording_id == FIRST)
            .all(|example| example.start_ms < 5_000),
        "the cancelled recovered group must not leave a late voice example"
    );
    assert!(second.visual.debug_bounds("batch-pending").is_none());
    assert_eq!(
        second
            .cx
            .update(|cx| second.view.read(cx).queue_progress_text(FIRST)),
        Some("1 saved · 1 cancelled".into())
    );
    second
        .runtime
        .block_on(controller(&second).shutdown())
        .unwrap();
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
    enqueue_individual(&desk, &controller, &detail, "first-0", Some(PERSON)).unwrap();
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first extraction was not held");
    window_action(&desk.cx, Control::Quit);
    desk.cx.run_until_parked();
    assert!(matches!(
        enqueue_individual(&desk, &controller, &detail, "first-1", Some(PERSON)),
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

fn batch_commit(desk: &mut Desk) -> &'static str {
    click(desk, "batch-person-person");
    let choice = desk.cx.update(|cx| {
        desk.view
            .read(cx)
            .batch_naming
            .armed_choice()
            .expect("the batch person is armed")
    });
    Box::leak(format!("batch-commit-{choice}").into_boxed_str())
}

fn group_status(desk: &Desk, status: SpeakerDecisionQueueStatus) -> bool {
    desk.cx.update(|cx| {
        desk.view
            .read(cx)
            .speaker_queue_view
            .status
            .as_ref()
            .is_some_and(|queue| {
                queue.entries.iter().any(|entry| {
                    matches!(entry.decision, SpeakerDecisionKind::SelectedGroup { .. })
                        && entry.status == status
                })
            })
    })
}

#[test]
fn batch_group_queues_while_inference_held_cancels_without_busy_lock_and_keeps_draft() {
    use jesinia_application::speakers::SpeakerQueries;
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    click(&mut desk, "speaker-review-view");

    // Keep an unsaved draft on a row outside the selection, then pick two.
    click(&mut desk, "review-identify-first-2");
    desk.visual.update(|window, cx| {
        desk.view.update(cx, |view, cx| {
            view.edit_text
                .update(cx, |input, cx| input.set_value("Unsaved draft", window, cx));
            cx.notify();
        });
    });
    click(&mut desk, "review-select-first-0");
    click(&mut desk, "review-select-first-1");
    click(&mut desk, "review-selection");

    let idle_before = desk
        .cx
        .update(|cx| desk.view.read(cx).speaker_queue.idle_events());
    desk.voices.hold_next();
    let commit = batch_commit(&mut desk);
    click(&mut desk, commit);
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("batch extraction was not held");
    wait_ui(&mut desk, "batch group claimed", |desk| {
        group_status(desk, SpeakerDecisionQueueStatus::Claimed)
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("batch-pending").is_some());
    assert!(desk.visual.debug_bounds("batch-cancel").is_some());
    assert!(desk.visual.debug_bounds("batch-summary").is_none());
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert!(
            !view.busy(),
            "held batch inference must not lock the workbench"
        );
        assert_eq!(view.pending, 0);
        assert_eq!(
            view.selected_segments().map(|selected| selected.len()),
            Some(2)
        );
        assert_eq!(view.editing_segment.as_deref(), Some("first-2"));
        assert_eq!(view.edit_text.read(cx).value().as_ref(), "Unsaved draft");
        let detail = view.detail.as_ref().unwrap();
        for id in ["first-0", "first-1"] {
            assert!(
                !detail
                    .corrections
                    .iter()
                    .any(|correction| correction.segment_id == id),
                "held batch must not look saved"
            );
        }
    });

    // Cancel while the first extraction is still held.
    click(&mut desk, "batch-cancel");
    wait_ui(&mut desk, "batch cancelled", |desk| {
        group_status(desk, SpeakerDecisionQueueStatus::Cancelled)
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("batch-pending").is_none());
    assert!(desk.visual.debug_bounds("batch-summary").is_some());
    desk.voices.release();
    wait_for(&desk, "cancelled embedding exits", || {
        desk.voices.completed.load(Ordering::SeqCst) >= 1
    });
    wait_ui(&mut desk, "cancelled runner goes idle", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue.idle_events() > idle_before && view.speaker_queue_view.settled()
        })
    });
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert_eq!(
            view.selected_segments().map(|selected| selected.len()),
            Some(2)
        );
        assert_eq!(view.editing_segment.as_deref(), Some("first-2"));
        assert_eq!(view.edit_text.read(cx).value().as_ref(), "Unsaved draft");
        assert_eq!(
            view.batch_summary_text(FIRST).as_deref(),
            Some("Nothing was saved. The batch was cancelled.")
        );
        let detail = view.detail.as_ref().unwrap();
        assert!(
            !detail
                .corrections
                .iter()
                .any(|correction| ["first-0", "first-1"].contains(&correction.segment_id.as_str()))
        );
    });

    // The picks and draft survive the cancellation; trying again queues a new
    // group and finishes without losing the draft.
    let commit = batch_commit(&mut desk);
    click(&mut desk, commit);
    wait_ui(&mut desk, "batch retry applied", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            !view.busy()
                && view.speaker_queue_view.settled()
                && view
                    .selected_segments()
                    .is_none_or(|selected| selected.is_empty())
                && view.detail.as_ref().is_some_and(|detail| {
                    ["first-0", "first-1"].iter().all(|id| {
                        detail.corrections.iter().any(|correction| {
                            correction.segment_id == *id
                                && correction.profile_id.as_deref() == Some(PERSON)
                        })
                    })
                })
                && view
                    .batch_summary_text(FIRST)
                    .is_some_and(|summary| summary.starts_with("2 named as"))
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("batch-summary").is_some());
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert_eq!(view.editing_segment.as_deref(), Some("first-2"));
        assert_eq!(view.edit_text.read(cx).value().as_ref(), "Unsaved draft");
    });
    let examples = desk
        .runtime
        .block_on(desk.store.examples(Some(PERSON)))
        .unwrap();
    assert_eq!(
        examples
            .iter()
            .filter(|example| example.recording_id == FIRST)
            .count(),
        2
    );
}

#[test]
fn batch_group_failure_is_atomic_and_selection_can_retry() {
    use jesinia_application::speakers::SpeakerQueries;
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    click(&mut desk, "review-select-first-0");
    click(&mut desk, "review-select-first-1");
    click(&mut desk, "review-selection");

    desk.voices.fail_next.store(true, Ordering::SeqCst);
    let commit = batch_commit(&mut desk);
    click(&mut desk, commit);
    wait_ui(&mut desk, "batch failure settled", |desk| {
        group_status(desk, SpeakerDecisionQueueStatus::Settled)
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("batch-pending").is_none());
    assert!(desk.visual.debug_bounds("batch-summary").is_some());
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert_eq!(
            view.selected_segments().map(|selected| selected.len()),
            Some(2)
        );
        let detail = view.detail.as_ref().unwrap();
        assert!(!detail.corrections.iter().any(|correction| {
            ["first-0", "first-1"].contains(&correction.segment_id.as_str())
        }));
        assert_eq!(
            view.batch_summary_text(FIRST).as_deref(),
            Some("Nothing was saved: Voice teaching didn't finish. Retry this decision.")
        );
    });
    let examples = desk
        .runtime
        .block_on(desk.store.examples(Some(PERSON)))
        .unwrap();
    assert!(examples.iter().all(|example| example.recording_id != FIRST));

    // Retry the exact same two picks.
    let commit = batch_commit(&mut desk);
    click(&mut desk, commit);
    wait_ui(&mut desk, "batch failure retry applied", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            !view.busy()
                && view.speaker_queue_view.settled()
                && view
                    .selected_segments()
                    .is_none_or(|selected| selected.is_empty())
                && view.detail.as_ref().is_some_and(|detail| {
                    ["first-0", "first-1"].iter().all(|id| {
                        detail.corrections.iter().any(|correction| {
                            correction.segment_id == *id
                                && correction.profile_id.as_deref() == Some(PERSON)
                        })
                    })
                })
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("batch-summary").is_some());
}

fn group_entries(desk: &Desk) -> Vec<SpeakerDecisionQueueEntry> {
    desk.cx.update(|cx| {
        desk.view
            .read(cx)
            .speaker_queue_view
            .status
            .as_ref()
            .map(|status| {
                status
                    .entries
                    .iter()
                    .filter(|entry| {
                        matches!(entry.decision, SpeakerDecisionKind::SelectedGroup { .. })
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    })
}

#[test]
fn two_disjoint_batches_queue_while_first_held_and_cancel_is_targeted() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    click(&mut desk, "speaker-review-view");

    // First disjoint group: first-0 and first-1, held during extraction.
    click(&mut desk, "review-select-first-0");
    click(&mut desk, "review-select-first-1");
    click(&mut desk, "review-selection");
    desk.voices.hold_next();
    let first_commit = batch_commit(&mut desk);
    click(&mut desk, first_commit);
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first batch extraction was not held");
    wait_ui(&mut desk, "first batch claimed", |desk| {
        group_status(desk, SpeakerDecisionQueueStatus::Claimed)
    });
    let first_id = group_entries(&desk)
        .into_iter()
        .find(|entry| entry.status == SpeakerDecisionQueueStatus::Claimed)
        .expect("the held group is durable")
        .id;

    // Clear starts a fresh selection without cancelling the first group.
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("batch-person-person").is_none());
    click(&mut desk, "review-clear-selection");
    click(&mut desk, "review-select-first-2");
    click(&mut desk, "review-select-first-3");
    click(&mut desk, "review-selection");
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("batch-pending").is_some());
    assert!(desk.visual.debug_bounds("batch-pending-0").is_some());
    assert!(desk.visual.debug_bounds("batch-disclosure").is_some());
    let second_commit = batch_commit(&mut desk);
    click(&mut desk, second_commit);
    wait_ui(&mut desk, "second batch queued", |desk| {
        group_status(desk, SpeakerDecisionQueueStatus::Queued)
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("batch-pending-0").is_some());
    assert!(desk.visual.debug_bounds("batch-pending-1").is_some());
    assert!(desk.visual.debug_bounds("batch-cancel-0").is_some());
    assert!(desk.visual.debug_bounds("batch-cancel-1").is_some());
    let second_id = group_entries(&desk)
        .into_iter()
        .find(|entry| entry.status == SpeakerDecisionQueueStatus::Queued)
        .expect("the second group is durable")
        .id;
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert!(
            !view.busy(),
            "two pending batches must not lock the workbench"
        );
        assert_eq!(
            view.selected_segments().map(|selected| selected.len()),
            Some(2)
        );
        assert!(
            view.selected_segments().is_some_and(
                |selected| selected.contains("first-2") && selected.contains("first-3")
            ),
            "the newer disjoint picks stay selected"
        );
        let mut tracked = view.batch_naming.tracked_ids();
        tracked.sort();
        let mut ids = vec![first_id.clone(), second_id.clone()];
        ids.sort();
        assert_eq!(tracked, ids);
    });

    // Cancel only the second group by its durable ID; the first stays held.
    let cancel_second = leak_selector(format!("batch-cancel-{second_id}"));
    click(&mut desk, cancel_second);
    wait_ui(&mut desk, "second batch cancelled", |desk| {
        group_entries(desk).iter().any(|entry| {
            entry.id == second_id && entry.status == SpeakerDecisionQueueStatus::Cancelled
        })
    });
    draw(&mut desk);
    assert_eq!(
        group_entries(&desk)
            .into_iter()
            .find(|entry| entry.id == first_id)
            .unwrap()
            .status,
        SpeakerDecisionQueueStatus::Claimed
    );
    assert_eq!(
        group_entries(&desk)
            .into_iter()
            .find(|entry| entry.id == second_id)
            .unwrap()
            .status,
        SpeakerDecisionQueueStatus::Cancelled
    );
    assert!(desk.visual.debug_bounds("batch-pending-0").is_some());
    assert!(desk.visual.debug_bounds("batch-pending-1").is_none());
    desk.cx.update(|cx| {
        let tracked = desk.view.read(cx).batch_naming.tracked_ids();
        assert_eq!(tracked.as_slice(), std::slice::from_ref(&first_id));
    });
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert_eq!(
            view.selected_segments().map(|selected| selected.len()),
            Some(2),
            "cancelling one batch must not clear its selected turns"
        );
        assert!(
            view.selected_segments().is_some_and(
                |selected| selected.contains("first-2") && selected.contains("first-3")
            )
        );
    });

    // Releasing the first group finishes only the older group. Its completion
    // must leave the newer disjoint picks untouched.
    desk.voices.release();
    wait_ui(&mut desk, "first batch applied", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            !view.busy()
                && view.speaker_queue_view.settled()
                && view.detail.as_ref().is_some_and(|detail| {
                    ["first-0", "first-1"].iter().all(|id| {
                        detail.corrections.iter().any(|correction| {
                            correction.segment_id == *id
                                && correction.profile_id.as_deref() == Some(PERSON)
                        })
                    })
                })
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("batch-pending").is_none());
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert_eq!(
            view.selected_segments().map(|selected| selected.len()),
            Some(2),
            "an older group finishing must not clear newer picks"
        );
        assert!(
            view.selected_segments().is_some_and(
                |selected| selected.contains("first-2") && selected.contains("first-3")
            )
        );
        let detail = view.detail.as_ref().unwrap();
        assert!(!detail.corrections.iter().any(|correction| {
            ["first-2", "first-3"].contains(&correction.segment_id.as_str())
        }));
        assert_eq!(
            view.batch_summary_text(FIRST).as_deref(),
            Some("2 named as Synthetic Person. Voice teaching saved.")
        );
    });
}

fn leak_selector(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

#[test]
fn batch_group_refused_admission_leaves_no_phantom_tracking_or_lost_picks() {
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    click(&mut desk, "review-select-first-0");
    click(&mut desk, "review-select-first-1");
    click(&mut desk, "review-selection");
    let commit = batch_commit(&mut desk);
    desk.cx.update(|cx| {
        desk.view.read(cx).speaker_queue.close_admission();
    });
    click(&mut desk, commit);
    wait_ui(&mut desk, "queue refusal is reported", |desk| {
        desk.cx.update(|cx| {
            desk.view
                .read(cx)
                .last_error
                .as_deref()
                .is_some_and(|error| {
                    error.contains("Couldn’t prepare this batch")
                        || error.contains("Couldn’t queue this speaker choice")
                })
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("batch-pending").is_none());
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        assert!(view.batch_naming.tracked_ids().is_empty());
        assert_eq!(
            view.selected_segments().map(|selected| selected.len()),
            Some(2)
        );
        assert!(view.detail.as_ref().is_some_and(|detail| {
            !detail
                .corrections
                .iter()
                .any(|correction| ["first-0", "first-1"].contains(&correction.segment_id.as_str()))
        }));
    });
}

#[test]
fn duplicate_group_admission_tracks_the_existing_durable_id() {
    use jesinia_application::speakers::SpeakerQueries;
    let mut desk = launch_desk(false, false);
    open_first_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    click(&mut desk, "review-select-first-0");
    click(&mut desk, "review-select-first-1");
    click(&mut desk, "review-selection");
    batch_commit(&mut desk);

    // Another session already queued the identical exact group.
    desk.voices.hold_next();
    let detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    let item = controller(&desk)
        .prepare_group(&detail, PERSON, &["first-0".into(), "first-1".into()])
        .unwrap();
    let existing_id = match desk
        .runtime
        .block_on(controller(&desk).enqueue_prepared(item))
        .unwrap()
    {
        EnqueueSpeakerDecisionOutcome::Enqueued(entry) => entry.id,
        EnqueueSpeakerDecisionOutcome::Duplicate(_) => panic!("the first admission must be new"),
    };
    // Submit locally before the status snapshot from the other session lands,
    // so durable admission returns the existing entry's identity.
    let choice = desk.cx.update(|cx| {
        desk.view
            .read(cx)
            .batch_naming
            .armed_choice()
            .expect("the local person is armed")
    });
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, cx| {
            view.speaker_queue_view.status = None;
            view.commit_batch(choice, cx);
            cx.notify();
        });
    });
    wait_ui(&mut desk, "duplicate admission tracked", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).batch_naming.tracked_ids() == [existing_id.clone()])
    });
    desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        let tracked = view.batch_naming.tracked_ids();
        assert_eq!(tracked.as_slice(), std::slice::from_ref(&existing_id));
        assert!(!view.busy());
    });
    desk.voices.release();
    wait_ui(&mut desk, "duplicate group applied", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            !view.busy()
                && view.speaker_queue_view.settled()
                && view.batch_naming.tracked_ids().is_empty()
                && view
                    .selected_segments()
                    .is_none_or(|selected| selected.is_empty())
                && view.detail.as_ref().is_some_and(|detail| {
                    ["first-0", "first-1"].iter().all(|id| {
                        detail.corrections.iter().any(|correction| {
                            correction.segment_id == *id
                                && correction.profile_id.as_deref() == Some(PERSON)
                        })
                    })
                })
        })
    });
    let examples = desk
        .runtime
        .block_on(desk.store.examples(Some(PERSON)))
        .unwrap();
    assert_eq!(
        examples
            .iter()
            .filter(|example| example.recording_id == FIRST)
            .count(),
        2
    );
}
#[test]
fn coalesced_reidentify_waits_for_enqueue_ack_and_uses_updated_profile_evidence() {
    let mut desk = launch_desk(false, false);
    let candidates = rematch_candidates(&desk, SECOND);
    assert!(!candidates.is_empty());
    let before_pass = saved_passes(&desk, SECOND).pop().unwrap();
    let before_fingerprint = before_pass
        .voice
        .as_ref()
        .expect("baseline compared speech")
        .reference_fingerprint
        .clone();
    let before_examples = desk.runtime.block_on(desk.store.examples(None)).unwrap();
    desk.runtime.block_on(detect(&desk.store, FIRST));
    open_first_review(&mut desk);

    // Hold the enqueue before storage acknowledges it, then hold the first job
    // during extraction. A requested comparison must wait for both gaps.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, _| {
            view.speaker_queue_enqueue_hold = Some(gate.clone())
        })
    });
    desk.voices.hold_next();
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    assert!(
        desk.runtime
            .block_on(desk.store.speaker_decision_queue(FIRST))
            .unwrap()
            .is_empty(),
        "the click must still be before enqueue acknowledgement"
    );
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.speaker_queue_enqueues.get(FIRST).copied() == Some(1)
            && view.queue_progress_text(FIRST).is_none()
    }));
    for _ in 0..3 {
        click(&mut desk, "rematch-start");
    }
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("rematch-requested").is_some());
    assert!(desk.visual.debug_bounds("rematch-cancel").is_some());
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.rematch.running.is_none() && view.rematch.requested.contains(FIRST)
    }));

    gate.add_permits(1);
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first extraction was not held");
    wait_ui(&mut desk, "held choice claimed and counted", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.queue_progress_text(FIRST).as_deref() == Some("1 working")
                && view.speaker_queue_enqueues.get(FIRST).copied().unwrap_or(0) == 0
                && view.rematch.requested.contains(FIRST)
        })
    });
    assert!(saved_passes(&desk, FIRST).is_empty());
    for _ in 0..2 {
        click(&mut desk, "rematch-start");
    }
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.rematch.running.is_none()
            && view.rematch.requested.contains(FIRST)
            && view.queue_progress_text(FIRST).as_deref() == Some("1 working")
    }));

    desk.voices.release();
    wait_ui(&mut desk, "deferred comparison saved once", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view.settled()
                && view.rematch.running.is_none()
                && view.rematch.requested.is_empty()
                && view.detail.as_ref().is_some_and(|detail| {
                    detail.corrections.iter().any(|correction| {
                        correction.segment_id == "first-0"
                            && correction.profile_id.as_deref() == Some(PERSON)
                    })
                })
        }) && saved_passes(desk, FIRST).len() == 1
    });
    let after_pass = saved_passes(&desk, FIRST).pop().unwrap();
    let after_fingerprint = after_pass
        .voice
        .as_ref()
        .expect("deferred comparison compared speech")
        .reference_fingerprint
        .clone();
    assert_ne!(
        after_fingerprint, before_fingerprint,
        "the deferred pass must see the profile example taught by the settled choice"
    );
    assert!(after_pass.outcomes.iter().any(|outcome| {
        outcome.segment_id == "first-0"
            && matches!(
                outcome.result,
                jesinia_application::speakers::SavedRematchResult::Confirmed
            )
    }));
    let after_examples = desk.runtime.block_on(desk.store.examples(None)).unwrap();
    assert_eq!(
        after_examples.len(),
        before_examples.len() + 1,
        "only the queued choice teaches; the comparison adds no example"
    );
    let detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    assert_eq!(detail.corrections.len(), 1);
    assert_eq!(detail.corrections[0].segment_id, "first-0");
    assert_eq!(
        desk.cx
            .update(|cx| desk.view.read(cx).queue_progress_text(FIRST)),
        Some("1 saved".into())
    );
    desk.cx.update(|cx| {
        desk.view
            .update(cx, |view, _| view.speaker_queue_enqueue_hold = None)
    });
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn cross_recording_reidentify_waits_for_shared_queue_and_coalesces_clicks() {
    let mut desk = launch_desk(false, false);
    open_first_review(&mut desk);
    desk.voices.hold_next();
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first recording extraction was not held");
    wait_ui(&mut desk, "first recording choice held", |desk| {
        desk.cx.update(|cx| {
            desk.view.read(cx).queue_progress_text(FIRST).as_deref() == Some("1 working")
        })
    });

    // Move to another meeting whose own queue is empty, and click Re-identify
    // twice while the first meeting's shared model work is still held.
    open_second_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    wait_ui(&mut desk, "second review ready", |desk| {
        desk.visual.debug_bounds("rematch-start").is_some()
    });
    click(&mut desk, "rematch-start");
    click(&mut desk, "rematch-start");
    wait_ui(&mut desk, "second comparison requested once", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.rematch.running.is_none()
                && view.rematch.requested.len() == 1
                && view.rematch.requested.contains(SECOND)
        })
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("rematch-requested").is_some());
    assert!(desk.visual.debug_bounds("rematch-cancel").is_some());
    assert!(saved_passes(&desk, SECOND).is_empty());
    assert!(saved_passes(&desk, FIRST).is_empty());
    assert_eq!(
        desk.runtime
            .block_on(desk.store.speaker_decision_queue(FIRST))
            .unwrap()[0]
            .status,
        SpeakerDecisionQueueStatus::Claimed
    );

    // Navigating back does not retarget the requested comparison to the first
    // meeting; it remains bound to the second recording.
    open_first_review_while_queue_pending(&mut desk);
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.rematch.requested.contains(SECOND)
            && !view.rematch.requested.contains(FIRST)
            && view.rematch.running.is_none()
    }));

    desk.voices.release();
    wait_ui(
        &mut desk,
        "second comparison saves once after shared queue settles",
        |desk| {
            desk.cx.update(|cx| {
                let view = desk.view.read(cx);
                view.rematch.running.is_none()
                    && view.rematch.requested.is_empty()
                    && view.speaker_queue_view.settled()
            }) && saved_passes(desk, SECOND).len() == 1
        },
    );
    assert!(saved_passes(&desk, FIRST).is_empty());
    let first_rows = desk
        .runtime
        .block_on(desk.store.speaker_decision_queue(FIRST))
        .unwrap();
    assert_eq!(first_rows.len(), 1);
    assert_eq!(first_rows[0].status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        first_rows[0].outcome,
        Some(SpeakerDecisionOutcome::Applied { .. })
    ));
    let first_detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    assert!(first_detail.corrections.iter().any(|correction| {
        correction.segment_id == "first-0" && correction.profile_id.as_deref() == Some(PERSON)
    }));
    let saved = saved_passes(&desk, SECOND).pop().expect("one pass");
    assert_eq!(saved.recording_id, SECOND);
    assert!(saved.voice.is_some());
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn cancelled_pending_rematch_check_does_not_resurrect_the_request() {
    let mut desk = launch_desk(false, false);
    open_first_review(&mut desk);
    desk.voices.hold_next();
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first recording extraction was not held");
    wait_ui(&mut desk, "first recording choice held", |desk| {
        desk.cx.update(|cx| {
            desk.view.read(cx).queue_progress_text(FIRST).as_deref() == Some("1 working")
        })
    });
    open_second_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    wait_ui(&mut desk, "second review ready", |desk| {
        desk.visual.debug_bounds("rematch-start").is_some()
    });
    let check_hold = Arc::new(tokio::sync::Semaphore::new(0));
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, _| {
            view.rematch.check_hold = Some(check_hold.clone());
            view.rematch.check_held.store(false, Ordering::SeqCst);
        })
    });
    click(&mut desk, "rematch-start");
    click(&mut desk, "rematch-start");
    wait_ui(&mut desk, "second request waiting for check", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.rematch.running.is_none()
                && view.rematch.requested.contains(SECOND)
                && view.rematch.request_checking.is_some()
                && view.rematch.check_held.load(Ordering::SeqCst)
        })
    });
    click(&mut desk, "rematch-cancel");
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.rematch.requested.is_empty() && view.rematch.running.is_none()
    }));

    desk.voices.release();
    wait_for(&desk, "first recording work settles", || {
        let rows = desk
            .runtime
            .block_on(desk.store.speaker_decision_queue(FIRST))
            .unwrap();
        rows.len() == 1 && rows[0].status == SpeakerDecisionQueueStatus::Settled
    });
    check_hold.add_permits(1);
    wait_ui(
        &mut desk,
        "stale check completes without reviving request",
        |desk| {
            desk.cx.update(|cx| {
                let view = desk.view.read(cx);
                view.rematch.request_checking.is_none()
                    && view.rematch.requested.is_empty()
                    && view.rematch.running.is_none()
            })
        },
    );
    draw(&mut desk);
    assert!(saved_passes(&desk, SECOND).is_empty());
    assert!(saved_passes(&desk, FIRST).is_empty());
    desk.cx.update(|cx| {
        desk.view
            .update(cx, |view, _| view.rematch.check_hold = None)
    });
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn quit_during_pending_rematch_check_does_not_resurrect_the_request() {
    let mut desk = launch_desk(false, false);
    open_first_review(&mut desk);
    desk.voices.hold_next();
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first recording extraction was not held");
    wait_ui(&mut desk, "first recording choice held", |desk| {
        desk.cx.update(|cx| {
            desk.view.read(cx).queue_progress_text(FIRST).as_deref() == Some("1 working")
        })
    });
    open_second_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    wait_ui(&mut desk, "second review ready", |desk| {
        desk.visual.debug_bounds("rematch-start").is_some()
    });
    let check_hold = Arc::new(tokio::sync::Semaphore::new(0));
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, _| {
            view.rematch.check_hold = Some(check_hold.clone());
            view.rematch.check_held.store(false, Ordering::SeqCst);
        })
    });
    click(&mut desk, "rematch-start");
    click(&mut desk, "rematch-start");
    wait_ui(&mut desk, "second request waiting for check", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.rematch.running.is_none()
                && view.rematch.requested.contains(SECOND)
                && view.rematch.request_checking.is_some()
                && view.rematch.check_held.load(Ordering::SeqCst)
        })
    });
    window_action(&desk.cx, Control::Quit);
    desk.cx.run_until_parked();
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.quit.draining() && view.rematch.requested.is_empty() && view.rematch.running.is_none()
    }));
    check_hold.add_permits(1);
    wait_ui(&mut desk, "pending check clears after quit", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.rematch.request_checking.is_none()
                && view.rematch.requested.is_empty()
                && view.rematch.running.is_none()
        })
    });
    desk.voices.release();
    wait_for(&desk, "desktop shutdown completes", || {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.queue_shutdown_complete && view.quit.phase == QuitPhase::Exiting
        })
    });
    draw(&mut desk);
    assert!(saved_passes(&desk, SECOND).is_empty());
}

#[test]
fn comparison_pass_holds_shared_queue_claims_until_it_finishes() {
    let mut desk = launch_desk(false, false);
    open_second_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    wait_ui(&mut desk, "second review ready", |desk| {
        desk.visual.debug_bounds("rematch-start").is_some()
    });
    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, _| {
            view.rematch.hold = Some(hold.clone());
            view.rematch.held.store(false, Ordering::SeqCst);
        })
    });
    click(&mut desk, "rematch-start");
    wait_ui(&mut desk, "comparison held before save", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.rematch
                .running
                .as_ref()
                .is_some_and(|running| running.recording == SECOND)
                && view.rematch.held.load(Ordering::SeqCst)
        })
    });

    // Queue new work on another recording while the comparison owns the
    // shared model turn. It stays durably queued until the pass finishes.
    let first_detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    let outcome = enqueue_individual(
        &desk,
        &controller(&desk),
        &first_detail,
        "first-0",
        Some(PERSON),
    )
    .unwrap();
    assert!(matches!(
        outcome,
        EnqueueSpeakerDecisionOutcome::Enqueued(_)
    ));
    desk.cx.run_until_parked();
    let queued = desk
        .runtime
        .block_on(desk.store.speaker_decision_queue(FIRST))
        .unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].status, SpeakerDecisionQueueStatus::Queued);
    assert_eq!(queued[0].attempts, 0);
    assert!(queued[0].claim.is_none());
    let before_release = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    assert!(before_release.corrections.is_empty());

    hold.add_permits(1);
    wait_ui(
        &mut desk,
        "comparison and queued work finish in sequence",
        |desk| {
            let rows = desk
                .runtime
                .block_on(desk.store.speaker_decision_queue(FIRST))
                .unwrap();
            let saved = saved_passes(desk, SECOND);
            desk.cx.update(|cx| {
                let view = desk.view.read(cx);
                view.rematch.running.is_none() && view.rematch.requested.is_empty()
            }) && rows.len() == 1
                && rows[0].status == SpeakerDecisionQueueStatus::Settled
                && matches!(
                    rows[0].outcome,
                    Some(SpeakerDecisionOutcome::Applied { .. })
                )
                && saved.len() == 1
        },
    );
    assert!(saved_passes(&desk, FIRST).is_empty());
    let detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    assert!(detail.corrections.iter().any(|correction| {
        correction.segment_id == "first-0" && correction.profile_id.as_deref() == Some(PERSON)
    }));
    desk.cx
        .update(|cx| desk.view.update(cx, |view, _| view.rematch.hold = None));
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn deferred_reidentify_request_can_be_cancelled_before_the_queue_settles() {
    let mut desk = launch_desk(false, false);
    open_first_review(&mut desk);
    desk.voices.hold_next();
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first extraction was not held");
    wait_ui(&mut desk, "choice claimed", |desk| {
        desk.cx.update(|cx| {
            desk.view.read(cx).queue_progress_text(FIRST).as_deref() == Some("1 working")
        })
    });
    for _ in 0..2 {
        click(&mut desk, "rematch-start");
    }
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("rematch-requested").is_some());
    assert!(desk.visual.debug_bounds("rematch-cancel").is_some());
    click(&mut desk, "rematch-cancel");
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("rematch-requested").is_none());
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.rematch.requested.is_empty() && view.rematch.running.is_none()
    }));

    desk.voices.release();
    wait_ui(
        &mut desk,
        "cancelled request leaves the queue running",
        |desk| {
            desk.cx.update(|cx| {
                let view = desk.view.read(cx);
                view.speaker_queue_view.settled()
                    && view.detail.as_ref().is_some_and(|detail| {
                        detail.corrections.iter().any(|correction| {
                            correction.segment_id == "first-0"
                                && correction.profile_id.as_deref() == Some(PERSON)
                        })
                    })
            })
        },
    );
    draw(&mut desk);
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.rematch.running.is_none() && view.rematch.requested.is_empty()
    }));
    assert!(saved_passes(&desk, FIRST).is_empty());
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn deferred_reidentify_stays_bound_to_its_recording_across_navigation() {
    let mut desk = launch_desk(false, false);
    desk.runtime.block_on(detect(&desk.store, FIRST));
    open_first_review(&mut desk);
    desk.voices.hold_next();
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first extraction was not held");
    wait_ui(&mut desk, "first choice held", |desk| {
        desk.cx.update(|cx| {
            desk.view.read(cx).queue_progress_text(FIRST).as_deref() == Some("1 working")
        })
    });
    for _ in 0..3 {
        click(&mut desk, "rematch-start");
    }
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.rematch.running.is_none() && view.rematch.requested.contains(FIRST)
    }));

    open_second_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("queue-progress").is_none());
    assert!(desk.visual.debug_bounds("rematch-requested").is_none());
    assert!(
        !desk
            .cx
            .update(|cx| desk.view.read(cx).rematch.requested.contains(SECOND))
    );

    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, _| {
            view.rematch.hold = Some(hold.clone());
            view.rematch.held.store(false, Ordering::SeqCst);
        })
    });
    desk.voices.release();
    wait_ui(
        &mut desk,
        "original recording compares in background",
        |desk| {
            desk.cx.update(|cx| {
                let view = desk.view.read(cx);
                view.rematch
                    .running
                    .as_ref()
                    .is_some_and(|running| running.recording == FIRST)
                    && view.rematch.held.load(Ordering::SeqCst)
            })
        },
    );
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("rematch-busy").is_some());
    assert!(desk.visual.debug_bounds("queue-progress").is_none());
    assert!(saved_passes(&desk, FIRST).is_empty());
    assert!(saved_passes(&desk, SECOND).is_empty());
    hold.add_permits(1);
    wait_ui(&mut desk, "original comparison saved", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.rematch.running.is_none() && view.rematch.requested.is_empty()
        }) && saved_passes(desk, FIRST).len() == 1
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("queue-progress").is_none());
    assert!(saved_passes(&desk, SECOND).is_empty());

    // A delayed idle or settlement-looking event from the first recording
    // cannot retarget the second: no request exists for it and no pass runs.
    desk.cx.update(|cx| {
        desk.view
            .update(cx, |view, cx| view.wake_all_requested_rematches(cx))
    });
    draw(&mut desk);
    assert!(saved_passes(&desk, SECOND).is_empty());
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.rematch.running.is_none() && view.rematch.requested.is_empty()
    }));
    desk.cx
        .update(|cx| desk.view.update(cx, |view, _| view.rematch.hold = None));
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn deferred_reidentify_waits_for_parallel_work_without_clobbering_it() {
    let mut desk = launch_desk(false, false);
    desk.runtime.block_on(detect(&desk.store, FIRST));
    open_first_review(&mut desk);
    desk.voices.hold_next();
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first extraction was not held");
    wait_ui(&mut desk, "choice claimed", |desk| {
        desk.cx.update(|cx| {
            desk.view.read(cx).queue_progress_text(FIRST).as_deref() == Some("1 working")
        })
    });
    for _ in 0..2 {
        click(&mut desk, "rematch-start");
    }
    assert!(
        desk.cx
            .update(|cx| desk.view.read(cx).rematch.requested.contains(FIRST))
    );

    // A parallel suggestion action or batch save holds a Workbench task slot.
    desk.cx
        .update(|cx| desk.view.update(cx, |view, _| view.pending += 1));
    desk.voices.release();
    wait_ui(
        &mut desk,
        "queue settles while parallel work holds",
        |desk| {
            desk.cx.update(|cx| {
                let view = desk.view.read(cx);
                view.speaker_queue_view.settled()
                    && view.queue_progress_text(FIRST).as_deref() == Some("1 saved")
                    && view.rematch.requested.contains(FIRST)
            })
        },
    );
    draw(&mut desk);
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.rematch.running.is_none() && view.rematch.requested.contains(FIRST)
    }));
    assert!(saved_passes(&desk, FIRST).is_empty());

    desk.cx.update(|cx| {
        desk.view.update(cx, |view, cx| {
            view.pending -= 1;
            cx.notify();
        })
    });
    wait_ui(
        &mut desk,
        "deferred comparison starts after parallel work",
        |desk| {
            desk.cx.update(|cx| {
                let view = desk.view.read(cx);
                view.rematch.running.is_none() && view.rematch.requested.is_empty() && !view.busy()
            }) && saved_passes(desk, FIRST).len() == 1
        },
    );
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn deferred_reidentify_is_dropped_when_the_recording_is_deleted() {
    let mut desk = launch_desk(false, false);
    open_first_review(&mut desk);
    desk.voices.hold_next();
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first extraction was not held");
    wait_ui(&mut desk, "choice claimed", |desk| {
        desk.cx.update(|cx| {
            desk.view.read(cx).queue_progress_text(FIRST).as_deref() == Some("1 working")
        })
    });
    for _ in 0..2 {
        click(&mut desk, "rematch-start");
    }
    assert!(
        desk.cx
            .update(|cx| desk.view.read(cx).rematch.requested.contains(FIRST))
    );
    desk.cx.update(|cx| {
        desk.view
            .update(cx, |view, cx| view.forget_deleted_recording(FIRST, cx))
    });
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.rematch.requested.is_empty() && view.rematch.running.is_none()
    }));
    desk.voices.release();
    wait_for(&desk, "held choice settles after deletion", || {
        desk.runtime
            .block_on(desk.store.speaker_decision_queue(FIRST))
            .unwrap()
            .iter()
            .all(|entry| entry.status == SpeakerDecisionQueueStatus::Settled)
    });
    desk.cx.run_until_parked();
    draw(&mut desk);
    assert!(
        desk.cx
            .update(|cx| desk.view.read(cx).rematch.running.is_none())
    );
    assert!(saved_passes(&desk, FIRST).is_empty());
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn deletion_revokes_an_active_rematch_before_its_save() {
    let mut desk = launch_desk(false, false);
    desk.runtime.block_on(detect(&desk.store, FIRST));
    open_first_review(&mut desk);
    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    desk.cx.update(|cx| {
        desk.view.update(cx, |view, _| {
            view.rematch.hold = Some(hold.clone());
            view.rematch.held.store(false, Ordering::SeqCst);
        })
    });
    click(&mut desk, "rematch-start");
    wait_ui(&mut desk, "active comparison held before save", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.rematch.running.is_some() && view.rematch.held.load(Ordering::SeqCst)
        })
    });
    desk.cx.update(|cx| {
        desk.view
            .update(cx, |view, cx| view.forget_deleted_recording(FIRST, cx))
    });
    hold.add_permits(1);
    wait_ui(
        &mut desk,
        "active comparison stops without saving",
        |desk| {
            desk.cx
                .update(|cx| desk.view.read(cx).rematch.running.is_none())
        },
    );
    assert!(saved_passes(&desk, FIRST).is_empty());
    desk.cx
        .update(|cx| desk.view.update(cx, |view, _| view.rematch.hold = None));
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}

#[test]
fn deferred_reidentify_is_dropped_on_quit() {
    let mut desk = launch_desk(false, false);
    open_first_review(&mut desk);
    desk.voices.hold_next();
    click(&mut desk, "review-identify-first-0");
    click(&mut desk, "assign-first-0-person");
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("first extraction was not held");
    wait_ui(&mut desk, "choice claimed", |desk| {
        desk.cx.update(|cx| {
            desk.view.read(cx).queue_progress_text(FIRST).as_deref() == Some("1 working")
        })
    });
    for _ in 0..2 {
        click(&mut desk, "rematch-start");
    }
    assert!(
        desk.cx
            .update(|cx| desk.view.read(cx).rematch.requested.contains(FIRST))
    );
    window_action(&desk.cx, Control::Quit);
    desk.cx.run_until_parked();
    assert!(desk.cx.update(|cx| {
        let view = desk.view.read(cx);
        view.quit.draining() && view.rematch.requested.is_empty() && view.rematch.running.is_none()
    }));
    desk.voices.release();
    wait_for(&desk, "queue shutdown completes before exit", || {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.queue_shutdown_complete && view.quit.phase == QuitPhase::Exiting
        })
    });
    desk.cx.run_until_parked();
    assert!(saved_passes(&desk, FIRST).is_empty());
}

#[test]
fn queue_progress_summary_counts_all_durable_kinds_and_clears_on_switch() {
    let mut desk = launch_desk(false, false);
    desk.runtime.block_on(detect(&desk.store, FIRST));
    let candidates = rematch_candidates(&desk, FIRST);
    assert!(!candidates.is_empty());
    open_first_review(&mut desk);
    let detail = desk
        .runtime
        .block_on(desk.store.detail(FIRST))
        .unwrap()
        .unwrap();
    let queue = controller(&desk);
    refresh(&desk, &queue, FIRST);
    let candidate = &candidates[0];
    let others: Vec<String> = detail
        .segments
        .iter()
        .filter(|segment| segment.id != candidate.segment_id)
        .map(|segment| segment.id.clone())
        .collect();
    assert!(others.len() >= 3);

    desk.voices.hold_next();
    desk.runtime
        .block_on(queue.enqueue_suggestion(&detail, candidate, SuggestionQueueAction::Accept, None))
        .unwrap();
    desk.runtime
        .block_on(async { tokio::time::timeout(WAIT, desk.voices.entered.notified()).await })
        .expect("suggestion extraction was not held");
    desk.runtime
        .block_on(queue.enqueue_group(&detail, PERSON.into(), others[..2].to_vec()))
        .unwrap();
    let individual =
        match enqueue_individual(&desk, &queue, &detail, &others[2], Some(PERSON)).unwrap() {
            EnqueueSpeakerDecisionOutcome::Enqueued(entry) => entry.id,
            EnqueueSpeakerDecisionOutcome::Duplicate(_) => panic!("individual duplicated"),
        };
    assert!(matches!(
        desk.runtime
            .block_on(queue.cancel_decision(&individual))
            .unwrap(),
        CancelSpeakerDecisionOutcome::Cancelled(entry) if entry.id == individual
    ));
    wait_ui(&mut desk, "all durable kinds counted", |desk| {
        desk.cx
            .update(|cx| desk.view.read(cx).queue_progress_text(FIRST))
            .as_deref()
            == Some("1 queued · 1 working · 1 cancelled")
    });
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("queue-progress").is_some());
    for width in [560., 720., 1100.] {
        desk.visual
            .simulate_resize(gpui::size(gpui::px(width), gpui::px(900.)));
        draw(&mut desk);
        let reader =
            super::transcript_review_checks::bounds(&mut desk.visual, "current-reader-body");
        let summary = super::transcript_review_checks::bounds(&mut desk.visual, "queue-progress");
        assert!(
            summary.left() >= reader.left() - gpui::px(1.)
                && summary.right() <= reader.right() + gpui::px(1.),
            "{width}: summary {summary:?} leaves {reader:?}"
        );
    }
    desk.visual
        .simulate_resize(gpui::size(gpui::px(1100.), gpui::px(1800.)));

    desk.voices.release();
    wait_ui(&mut desk, "summary reconciles terminal outcomes", |desk| {
        desk.cx.update(|cx| {
            let view = desk.view.read(cx);
            view.speaker_queue_view.settled()
                && view
                    .queue_progress_text(FIRST)
                    .is_some_and(|text| text.contains("2 saved") && text.contains("1 cancelled"))
        })
    });
    let summary = desk
        .cx
        .update(|cx| desk.view.read(cx).queue_progress_text(FIRST));
    assert_eq!(summary.as_deref(), Some("2 saved · 1 cancelled"));

    open_second_ui(&mut desk);
    click(&mut desk, "speaker-review-view");
    draw(&mut desk);
    assert!(desk.visual.debug_bounds("queue-progress").is_none());
    assert!(
        desk.cx
            .update(|cx| desk.view.read(cx).queue_progress_text(SECOND).is_none())
    );
    desk.runtime.block_on(controller(&desk).shutdown()).unwrap();
}
