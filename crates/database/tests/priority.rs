//! Dictation beside meeting finalization: real services, SQLite and lock files.
//! Audio is synthetic and the engine is a double that takes turns through the
//! production arbitration; no model runs.
use async_trait::async_trait;
use jesinia_application::{
    capture::*, dictation::*, jobs::ProcessingQueries, meeting::*, processing::*,
    processing_control::*, settings::*, *,
};
use jesinia_database::*;
use jesinia_domain::{
    gestures::{InsertionTarget, Shortcut},
    *,
};
use jesinia_infrastructure::{
    jobs::FileProcessingOwnership,
    models::ModelFiles,
    priority::{ModelTurn, PriorityReservation, select_reservation},
};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

struct FixtureCaptureLease;
impl jesinia_application::capture::CaptureLease for FixtureCaptureLease {}

const LIMIT: Duration = Duration::from_secs(10);
const WORDS: &str = "dictated words";
/// Claimed during the first chunk's inference: nothing of the second starts first.
const BETWEEN_CHUNKS: [&str; 7] = [
    "decode:0",
    "meeting:0",
    "dictation",
    "decode:1",
    "meeting:1",
    "decode:2",
    "meeting:2",
];

async fn until(what: &str, mut ready: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(LIMIT, async {
        while !ready().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}
fn log(root: &Path) -> Vec<String> {
    std::fs::read_to_string(root.join("log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

struct Models(PathBuf);
#[async_trait]
impl LocalModels for Models {
    async fn selection(&self) -> Result<ModelSelection, CapabilityError> {
        let off = self.0.join("preload-off").exists();
        if off {
            std::fs::write(self.0.join("off-observed"), []).unwrap();
        }
        Ok(ModelSelection {
            dictation_residency: if off {
                jesinia_application::DictationResidency::SaveMemory
            } else {
                Default::default()
            },
            ..Default::default()
        })
    }
    async fn list(&self) -> Result<Vec<ModelInfo>, CapabilityError> {
        Ok(vec![])
    }
    async fn verify(&self, id: &str) -> Result<ModelInfo, CapabilityError> {
        Ok(ModelInfo {
            id: id.into(),
            category: "asr".into(),
            revision: "1".into(),
            installed: true,
            verified: true,
            bytes: Some(1),
            license: "fixture".into(),
            path: None,
            experimental_word_timestamps: false,
            detail: json!({}),
        })
    }
    async fn install(&self, _: &str) -> Result<ModelInfo, CapabilityError> {
        unreachable!()
    }
    async fn select(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }
    async fn select_embedding(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }
    async fn remove(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }
}

/// A meeting takes three chunks. It waits for `go` during the first inference
/// call, or, with a `gate-preparation` file, while preparing the second.
struct Engine {
    root: PathBuf,
    reservation: Arc<dyn PriorityReservation>,
}
#[async_trait]
impl SpeechProcessing for Engine {
    async fn warm_dictation(&self, model: &str) -> Result<PreloadState, CapabilityError> {
        std::fs::write(self.root.join("warming"), model).unwrap();
        // Even a stalled preload must not prevent key handling or shutdown.
        std::future::pending().await
    }
    async fn process(
        &self,
        _: &RunProcessingInput,
        _: &AudioTrack,
        _: &ProcessingRun,
    ) -> Result<EngineOutput, CapabilityError> {
        unreachable!("runs are controlled")
    }
    async fn process_controlled(
        &self,
        _: &RunProcessingInput,
        track: &AudioTrack,
        run: &ProcessingRun,
        control: ProcessingControl,
    ) -> Result<EngineOutput, CapabilityError> {
        let (root, reservation) = (self.root.clone(), self.reservation.clone());
        let (track, run) = (track.clone(), run.clone());
        tokio::task::spawn_blocking(move || {
            let models = Arc::new(ModelFiles::new(root.join("models")));
            let mut turn = ModelTurn::take(models, reservation, control.clone())?;
            let note = |line: String| {
                std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(root.join("log"))
                    .and_then(|mut file| file.write_all(format!("{line}\n").as_bytes()))
                    .map_err(CapabilityError::new)
            };
            let mut raw = json!([{"text": WORDS, "evidence": {}}]);
            if run.recording_id == "meeting" {
                let preparing = root.join("gate-preparation").exists();
                let wait_for_go = || {
                    while !root.join("go").exists() {
                        control.check()?;
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Ok::<_, CapabilityError>(())
                };
                for chunk in 0..3 {
                    turn.decode_then_prepare(
                        || Ok("fixture".into()),
                        || note(format!("decode:{chunk}")),
                        || {
                            if preparing && chunk == 1 {
                                std::fs::write(root.join("preparing"), b"")
                                    .map_err(CapabilityError::new)?;
                                wait_for_go()?;
                            }
                            Ok(())
                        },
                    )?;
                    note(format!("meeting:{chunk}"))?;
                    if !preparing && chunk == 0 {
                        wait_for_go()?;
                    }
                }
                raw = json!([]);
            } else {
                note("dictation".into())?;
            }
            let text = if run.recording_id == "meeting" {
                "meeting words"
            } else {
                WORDS
            };
            Ok(EngineOutput {
                segments: vec![TranscriptSegment {
                    id: format!("{}-s", run.id),
                    recording_id: run.recording_id.clone(),
                    run_id: run.id.clone(),
                    track_id: Some(track.id.clone()),
                    ordinal: 0,
                    start_ms: Some(0),
                    end_ms: Some(1000),
                    text: text.into(),
                    speaker_claim: None,
                    evidence: json!({}),
                }],
                intervals: vec![],
                raw,
                metrics: json!({"simulated":true}),
            })
        })
        .await
        .map_err(CapabilityError::new)?
    }
}

/// Names each recording after its first track kind: meetings capture system audio.
struct Capture(AtomicUsize);
#[async_trait]
impl AudioCapture for Capture {
    fn current_status(&self) -> Value {
        json!({})
    }
    async fn devices(&self) -> Result<Value, CapabilityError> {
        unreachable!()
    }
    async fn permissions(&self) -> Result<Value, CapabilityError> {
        unreachable!()
    }
    async fn record(
        &self,
        request: &CaptureRecordingInput,
        _: Arc<AtomicBool>,
    ) -> Result<jesinia_application::capture::CapturedAudio, CapabilityError> {
        let id = if request.system_audio {
            "meeting".to_owned()
        } else {
            format!("dictation-{}", self.0.fetch_add(1, Ordering::SeqCst))
        };
        Ok(jesinia_application::capture::CapturedAudio {
            bundle: ImportBundle {
                recording: Recording {
                    id: id.clone(),
                    source_key: format!("fixture:{id}"),
                    source_kind: "meeting".into(),
                    source_title: "Synthetic".into(),
                    title_override: None,
                    generated_title: None,
                    created_at: "2026-01-01".into(),
                    duration_ms: Some(1000),
                    metadata: json!({}),
                },
                tracks: vec![AudioTrack {
                    id: format!("{id}-track"),
                    recording_id: id,
                    kind: TrackKind::Microphone,
                    path: "/synthetic/audio.wav".into(),
                    start_offset_ms: Some(0),
                    sample_rate: Some(16000),
                    duration_ms: Some(1000),
                    available: true,
                    size_bytes: None,
                    modified_unix_ms: None,
                    provenance: json!({}),
                }],
                segments: vec![],
                original: json!({}),
                warnings: vec![],
            },
            lease: Box::new(FixtureCaptureLease),
        })
    }
}

/// Stands in for the helper and the AI route. `now` is its clock.
struct Delivery {
    reservation: Arc<dyn PriorityReservation>,
    now: AtomicU64,
    inserted: Mutex<Vec<String>>,
    claimed_during_transform: Mutex<Vec<bool>>,
}
#[async_trait]
impl TextInsertion for Delivery {
    async fn insert(
        &self,
        _: &InsertionTarget,
        text: &str,
        expires_at: f64,
    ) -> Result<InsertionReport, CapabilityError> {
        if self.now.load(Ordering::SeqCst) as f64 > expires_at {
            return Err(CapabilityError::message("synthetic: expired"));
        }
        self.inserted.lock().unwrap().push(text.into());
        Ok(InsertionReport {
            method: "fixture".into(),
            verification: "value_readback".into(),
            clipboard_status: None,
        })
    }
}
#[async_trait]
impl TextTransformation for Delivery {
    async fn transform(&self, _: &PromptProfile, raw: &str) -> Result<String, CapabilityError> {
        self.claimed_during_transform
            .lock()
            .unwrap()
            .push(self.reservation.held());
        Ok(raw.into())
    }
}

struct App {
    store: Arc<SqliteStore>,
    delivery: Arc<Delivery>,
    settings: Arc<SettingsService>,
    dictation: Arc<DictationService>,
    meeting: Arc<MeetingService>,
}
/// The default composition: the reservation comes from Entry's selection with no setting.
async fn app(root: &Path) -> App {
    let reservation = select_reservation(None, None, false, root).unwrap();
    compose(root, reservation).await
}
async fn compose(root: &Path, reservation: Arc<dyn PriorityReservation>) -> App {
    let database = root.join("test.db");
    if !database.exists() {
        create_empty(&database).await.unwrap();
        migrate(&database).await.unwrap();
    }
    let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
    let ownership = Arc::new(FileProcessingOwnership::for_database(&database).unwrap());
    let models = Arc::new(Models(root.into()));
    let engine = Arc::new(Engine {
        root: root.into(),
        reservation: reservation.clone(),
    });
    let processing = Arc::new(ProcessingService::new(
        store.clone(),
        store.clone(),
        models.clone(),
        engine,
        store.clone(),
        ownership.clone(),
        store.clone(),
    ));
    let delivery = Arc::new(Delivery {
        reservation: reservation.clone(),
        now: AtomicU64::new(100),
        inserted: Default::default(),
        claimed_during_transform: Default::default(),
    });
    let capture = Arc::new(CaptureService::new(
        Arc::new(Capture(AtomicUsize::new(0))),
        store.clone(),
    ));
    let settings = Arc::new(SettingsService::new(
        store.clone(),
        store.clone(),
        delivery.clone(),
    ));
    let dictation = Arc::new(DictationService::new(
        capture.clone(),
        processing.clone(),
        settings.clone(),
        delivery.clone(),
        store.clone(),
        reservation,
    ));
    let meeting = Arc::new(MeetingService::new(
        capture,
        store.clone(),
        store.clone(),
        models,
        processing,
        ownership,
    ));
    App {
        store,
        delivery,
        settings,
        dictation,
        meeting,
    }
}

fn meeting_input() -> RecordMeetingInput {
    RecordMeetingInput {
        capture: CaptureRecordingInput {
            microphone_uid: None,
            backup_microphone_uid: None,
            system_audio: true,
            title: "Synthetic meeting".into(),
            duration: jesinia_application::capture::CaptureDuration::Timed { maximum_seconds: 1 },
            app_fallback_title: false,
            final_transcription: None,
            release: None,
        },
        transcribe_after_stop: true,
        analyze_speakers: false,
        recognition: None,
    }
}
async fn record_meeting(meeting: Arc<MeetingService>) {
    let report = meeting
        .record(meeting_input(), Arc::new(AtomicBool::new(false)))
        .await
        .unwrap();
    assert_eq!(report.finalization.unwrap().status, "completed");
}
fn target() -> InsertionTarget {
    InsertionTarget {
        bundle_id: "com.example.fixture".into(),
        process_id: 1,
        element_token: "fixture".into(),
    }
}
/// A dictation whose key was released at 100, so text expires at 110.
fn dictate(app: &App) -> (DictationControl, tokio::task::JoinHandle<DictationReceipt>) {
    let control = DictationControl::default();
    control.stop.store(true, Ordering::SeqCst);
    control.insert_before.set(110.0).unwrap();
    let (service, owned) = (app.dictation.clone(), control.clone());
    let task = tokio::spawn(async move {
        let input = DictateSpeechInput {
            microphone_uid: "synthetic".into(),
            target: target(),
        };
        service.dictate(input, owned).await.unwrap()
    });
    (control, task)
}
async fn runs(app: &App, recording: &str) -> Vec<ProcessingRun> {
    app.store
        .detail(recording)
        .await
        .unwrap()
        .map(|d| d.runs)
        .unwrap_or_default()
}

/// The dictation claims the engine while the meeting holds it in its first chunk.
async fn dictate_during_meeting(root: &Path, app: &App) {
    let preparing = root.join("gate-preparation").exists();
    until("the gated meeting chunk", async || {
        if preparing {
            root.join("preparing").exists()
        } else {
            log(root) == ["decode:0", "meeting:0"]
        }
    })
    .await;
    let observer = select_reservation(None, None, false, root).unwrap();
    let (_control, dictation) = dictate(app);
    until("the dictation claim", async || observer.held()).await;
    std::fs::write(root.join("go"), b"").unwrap();
    let receipt = tokio::time::timeout(LIMIT, dictation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.status, "inserted", "{:?}", receipt.failure);
    assert_eq!(*app.delivery.inserted.lock().unwrap(), [WORDS]);
}
/// `expected` is the order of chunk decodes, inference calls and the dictation.
async fn assert_dictation_went_first(root: &Path, app: &App, expected: [&str; 7]) {
    assert_eq!(log(root), expected);
    let detail = app.store.detail("meeting").await.unwrap().unwrap();
    assert_eq!(detail.runs.len(), 1);
    assert_eq!(detail.runs[0].status, "completed");
    assert_eq!(detail.segments.len(), 1);
}

#[tokio::test]
async fn dictation_goes_before_the_next_meeting_chunk_in_one_process() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app(tmp.path()).await;
    let meeting = tokio::spawn(record_meeting(app.meeting.clone()));
    dictate_during_meeting(tmp.path(), &app).await;
    tokio::time::timeout(LIMIT, meeting).await.unwrap().unwrap();
    assert_dictation_went_first(tmp.path(), &app, BETWEEN_CHUNKS).await;
}

#[tokio::test]
async fn dictation_claimed_while_a_chunk_is_prepared_goes_before_its_inference() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("gate-preparation"), b"").unwrap();
    let app = app(tmp.path()).await;
    let meeting = tokio::spawn(record_meeting(app.meeting.clone()));
    dictate_during_meeting(tmp.path(), &app).await;
    tokio::time::timeout(LIMIT, meeting).await.unwrap().unwrap();
    assert_dictation_went_first(
        tmp.path(),
        &app,
        [
            "decode:0",
            "meeting:0",
            "decode:1",
            "dictation",
            "meeting:1",
            "decode:2",
            "meeting:2",
        ],
    )
    .await;
}

#[tokio::test]
async fn meeting_child() {
    let Some(root) = std::env::var_os("JESINIA_TEST_PRIORITY_ROOT") else {
        return;
    };
    record_meeting(app(Path::new(&root)).await.meeting).await;
}
#[tokio::test]
async fn dictation_goes_before_the_next_meeting_chunk_in_another_process() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app(tmp.path()).await;
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "meeting_child", "--nocapture"])
        .env("JESINIA_TEST_PRIORITY_ROOT", tmp.path())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    dictate_during_meeting(tmp.path(), &app).await;
    let status = tokio::time::timeout(LIMIT, child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
    assert_dictation_went_first(tmp.path(), &app, BETWEEN_CHUNKS).await;
}

#[tokio::test]
async fn a_waiting_meeting_run_can_be_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app(tmp.path()).await;
    let claim = select_reservation(None, None, false, tmp.path())
        .unwrap()
        .reserve()
        .await
        .unwrap();
    let meeting = app.meeting.clone();
    let meeting = tokio::spawn(async move {
        meeting
            .record(meeting_input(), Arc::new(AtomicBool::new(false)))
            .await
    });
    until("the meeting run", async || {
        !runs(&app, "meeting").await.is_empty()
    })
    .await;
    let id = runs(&app, "meeting").await[0].id.clone();
    ProcessingControlService::new(app.store.clone(), app.store.clone())
        .cancel(&id)
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(LIMIT, meeting)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert_eq!(
        app.store.run(&id).await.unwrap().unwrap().status,
        "interrupted"
    );
    assert!(log(tmp.path()).is_empty());
    drop(claim);
}

#[tokio::test]
async fn dictation_waits_past_the_insertion_limit_and_keeps_the_text() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app(tmp.path()).await;
    let models = ModelFiles::new(tmp.path().join("models"));
    let lease = models.acquire().unwrap();
    let (_control, dictation) = dictate(&app);
    until("the dictation run", async || {
        !runs(&app, "dictation-0").await.is_empty()
    })
    .await;
    app.delivery.now.store(200, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!dictation.is_finished());
    drop(lease);
    let receipt = tokio::time::timeout(LIMIT, dictation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.status, "retained_after_failure");
    assert_eq!(receipt.raw, WORDS);
    assert!(receipt.timings.transcription_seconds.unwrap() >= 0.3);
    assert!(receipt.timings.transform_seconds.is_some());
    assert!(receipt.timings.insertion_seconds.is_some());
    assert!(receipt.timings.release_to_outcome_seconds.is_none());
    assert!(receipt.failure.unwrap().contains("expired"));
    assert!(app.delivery.inserted.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cancelling_ends_the_wait_for_the_model() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app(tmp.path()).await;
    let _lease = ModelFiles::new(tmp.path().join("models"))
        .acquire()
        .unwrap();
    let (control, dictation) = dictate(&app);
    until("the dictation run", async || {
        !runs(&app, "dictation-0").await.is_empty()
    })
    .await;
    control.cancel();
    let receipt = tokio::time::timeout(LIMIT, dictation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.status, "cancelled");
    assert_eq!(runs(&app, "dictation-0").await[0].status, "interrupted");
}

struct Keys(Mutex<Option<tokio::sync::mpsc::Receiver<ShortcutEvent>>>);
struct Stream(tokio::sync::mpsc::Receiver<ShortcutEvent>);
#[async_trait]
impl ShortcutStream for Stream {
    async fn next_event(&mut self) -> Result<Option<ShortcutEvent>, CapabilityError> {
        Ok(self.0.recv().await)
    }
}
#[async_trait]
impl GlobalShortcuts for Keys {
    async fn listen(&self, _: &[Shortcut]) -> Result<Box<dyn ShortcutStream>, CapabilityError> {
        Ok(Box::new(Stream(self.0.lock().unwrap().take().unwrap())))
    }
}
struct Silent;
impl DictationObserver for Silent {
    fn event(&self, _: Value) {}
}
#[tokio::test]
async fn saved_listener_restore_reads_missing_and_disconnected_primary_with_backup() {
    type MicrophonePair = (String, Option<String>);
    struct RestoreKeys(Arc<Mutex<Vec<MicrophonePair>>>);
    struct Pending;
    #[async_trait]
    impl ShortcutStream for Pending {
        async fn next_event(&mut self) -> Result<Option<ShortcutEvent>, CapabilityError> {
            std::future::pending().await
        }
    }
    #[async_trait]
    impl GlobalShortcuts for RestoreKeys {
        async fn listen(&self, _: &[Shortcut]) -> Result<Box<dyn ShortcutStream>, CapabilityError> {
            unreachable!("restore uses the silent listener path")
        }
        async fn listen_without_prompt(
            &self,
            _: &[Shortcut],
            microphone_uid: &str,
            backup_microphone_uid: Option<&str>,
        ) -> Result<Box<dyn ShortcutStream>, CapabilityError> {
            self.0.lock().unwrap().push((
                microphone_uid.to_owned(),
                backup_microphone_uid.map(str::to_owned),
            ));
            Ok(Box::new(Pending))
        }
    }
    struct SilentObserver;
    impl DictationObserver for SilentObserver {
        fn event(&self, _: Value) {}
    }
    for (microphone_uid, backup, expected) in [
        (None, Some("backup-mic"), ("backup-mic".into(), None)),
        (
            Some("primary-mic"),
            Some("backup-mic"),
            ("primary-mic".into(), Some("backup-mic".into())),
        ),
        (Some("primary-mic"), None, ("primary-mic".into(), None)),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let app = app(tmp.path()).await;
        app.store
            .save_audio_preferences(&AudioPreferences {
                microphone_uid: microphone_uid.map(str::to_owned),
                meeting_backup_microphone_uid: backup.map(str::to_owned),
                ..Default::default()
            })
            .await
            .unwrap()
            .unwrap();
        app.settings
            .save_shortcuts(&[Shortcut {
                id: "f6".into(),
                key: "f6".into(),
                modifiers: vec![],
                enabled: true,
            }])
            .await
            .unwrap();
        let calls = Arc::new(Mutex::new(vec![]));
        let listener = DictationListener::new(
            Arc::new(RestoreKeys(calls.clone())),
            app.settings.clone(),
            app.dictation.clone(),
            Arc::new(SilentObserver),
        );
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn({
            let stop = stop.clone();
            let shutdown = shutdown.clone();
            async move { listener.restore_saved_until_shutdown(stop, &shutdown).await }
        });
        until("saved silent restore microphone check", async || {
            !calls.lock().unwrap().is_empty()
        })
        .await;
        stop.store(true, Ordering::SeqCst);
        tokio::time::timeout(LIMIT, task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(calls.lock().unwrap().as_slice(), &[expected]);
    }
}

#[tokio::test]
async fn stopping_the_listener_ends_the_wait_for_the_model() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app(tmp.path()).await;
    app.settings
        .save_shortcuts(&[Shortcut {
            id: "f6".into(),
            key: "f6".into(),
            modifiers: vec![],
            enabled: true,
        }])
        .await
        .unwrap();
    let _lease = ModelFiles::new(tmp.path().join("models"))
        .acquire()
        .unwrap();
    let (keys, events) = tokio::sync::mpsc::channel(2);
    let listener = DictationListener::new(
        Arc::new(Keys(Mutex::new(Some(events)))),
        app.settings.clone(),
        app.dictation.clone(),
        Arc::new(Silent),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    let listening = tokio::spawn(async move { listener.run("synthetic".into(), signal).await });
    until("listener warming selected model", async || {
        std::fs::read_to_string(tmp.path().join("warming")).ok()
            == Some(ModelSelection::default().asr)
    })
    .await;
    keys.send(ShortcutEvent::Down {
        binding: "f6".into(),
        target: target(),
    })
    .await
    .unwrap();
    keys.send(ShortcutEvent::Up {
        binding: "f6".into(),
        released_at: Some(1.0),
        released_continuous: Some(100.0),
    })
    .await
    .unwrap();
    until("the dictation run", async || {
        !runs(&app, "dictation-0").await.is_empty()
    })
    .await;
    stop.store(true, Ordering::SeqCst);
    tokio::time::timeout(LIMIT, listening)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let receipt = app.store.dictations().await.unwrap().remove(0);
    assert_eq!(receipt.status, "cancelled");
    let timings = &receipt.timings;
    assert!(timings.release_to_outcome_seconds.unwrap() >= timings.transcription_seconds.unwrap());
    assert_eq!(
        timings.preload_at_press.unwrap().state,
        PreloadState::Preparing
    );
    assert!(timings.insertion_seconds.is_none());
    let mut legacy = serde_json::to_value(receipt).unwrap();
    legacy.as_object_mut().unwrap().remove("timings");
    let restored: DictationReceipt = serde_json::from_value(legacy).unwrap();
    assert!(restored.timings.transcription_seconds.is_none());
    assert!(app.delivery.inserted.lock().unwrap().is_empty());
}

#[tokio::test]
async fn listener_shutdown_finishes_the_active_hold_and_refuses_another() {
    struct ReleaseObserver(Arc<tokio::sync::Notify>);
    impl DictationObserver for ReleaseObserver {
        fn event(&self, event: Value) {
            if event["state"] == "transcribing" {
                self.0.notify_one();
            }
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let app = app(tmp.path()).await;
    app.settings
        .save_shortcuts(&[Shortcut {
            id: "f6".into(),
            key: "f6".into(),
            modifiers: vec![],
            enabled: true,
        }])
        .await
        .unwrap();
    let lease = ModelFiles::new(tmp.path().join("models"))
        .acquire()
        .unwrap();
    let (keys, events) = tokio::sync::mpsc::channel(3);
    let released = Arc::new(tokio::sync::Notify::new());
    let listener = DictationListener::new(
        Arc::new(Keys(Mutex::new(Some(events)))),
        app.settings.clone(),
        app.dictation.clone(),
        Arc::new(ReleaseObserver(released.clone())),
    );
    let shutdown = Arc::new(AtomicBool::new(false));
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            listener
                .run_until_shutdown(
                    "synthetic".into(),
                    Arc::new(AtomicBool::new(false)),
                    &shutdown,
                )
                .await
        }
    });
    keys.send(ShortcutEvent::Down {
        binding: "f6".into(),
        target: target(),
    })
    .await
    .unwrap();
    until("the active dictation run", async || {
        !runs(&app, "dictation-0").await.is_empty()
    })
    .await;
    shutdown.store(true, Ordering::SeqCst);
    keys.send(ShortcutEvent::Up {
        binding: "f6".into(),
        released_at: Some(1.0),
        released_continuous: Some(100.0),
    })
    .await
    .unwrap();
    keys.send(ShortcutEvent::Down {
        binding: "f6".into(),
        target: target(),
    })
    .await
    .unwrap();
    tokio::time::timeout(LIMIT, released.notified())
        .await
        .unwrap();
    assert!(!task.is_finished());
    assert!(app.store.dictations().await.unwrap().is_empty());

    drop(lease);
    tokio::time::timeout(LIMIT, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let receipts = app.store.dictations().await.unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].status, "inserted");
    assert_eq!(receipts[0].raw, WORDS);
    assert!(app.store.detail("dictation-1").await.unwrap().is_none());
}

#[tokio::test]
async fn the_claim_ends_before_ai_transformation() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app(tmp.path()).await;
    app.settings
        .save_prompt(&PromptProfile {
            id: "fixture".into(),
            bundle_id: "com.example.fixture".into(),
            application_name: "Fixture".into(),
            enabled: true,
            prompt: "Keep the words".into(),
            executable: "/usr/bin/true".into(),
            arguments: vec![],
            route: "local".into(),
            authorized: true,
            timeout_seconds: 5,
            authorized_route: None,
        })
        .await
        .unwrap();
    let receipt = dictate(&app).1.await.unwrap();
    assert_eq!(receipt.status, "inserted", "{:?}", receipt.failure);
    assert_eq!(
        *app.delivery.claimed_during_transform.lock().unwrap(),
        [false]
    );
}

#[tokio::test]
async fn a_failed_reservation_still_records_and_waits_for_the_model() {
    let tmp = tempfile::tempdir().unwrap();
    let faulty = select_reservation(None, Some("reserve=1"), false, tmp.path()).unwrap();
    let app = compose(tmp.path(), faulty.clone()).await;
    let lease = ModelFiles::new(tmp.path().join("models"))
        .acquire()
        .unwrap();
    let (_control, dictation) = dictate(&app);
    until("the dictation run", async || {
        !runs(&app, "dictation-0").await.is_empty()
    })
    .await;
    assert!(!faulty.held());
    assert!(!dictation.is_finished());
    drop(lease);
    let receipt = tokio::time::timeout(LIMIT, dictation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.status, "inserted", "{:?}", receipt.failure);
}

#[tokio::test]
async fn disabled_preload_skips_the_engine_and_stops_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let app = app(tmp.path()).await;
    std::fs::write(tmp.path().join("preload-off"), []).unwrap();
    app.settings
        .save_shortcuts(&[Shortcut {
            id: "f6".into(),
            key: "f6".into(),
            modifiers: vec![],
            enabled: true,
        }])
        .await
        .unwrap();
    let (_keys, events) = tokio::sync::mpsc::channel(2);
    let listener = DictationListener::new(
        Arc::new(Keys(Mutex::new(Some(events)))),
        app.settings,
        app.dictation,
        Arc::new(Silent),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    let task = tokio::spawn(async move { listener.run("synthetic".into(), signal).await });
    until("read disabled preference", async || {
        tmp.path().join("off-observed").exists()
    })
    .await;
    stop.store(true, Ordering::SeqCst);
    tokio::time::timeout(LIMIT, task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!tmp.path().join("warming").exists());
}
