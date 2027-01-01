//! Real SQLite/filesystem/ownership adapters with deterministic inference, not model accuracy tests.
#[path = "fixtures/discard_preview.rs"]
mod discard_preview;
use discard_preview::discard_preview;

use async_trait::async_trait;
use jesinia_application::{
    analysis::*, audio_locations::*, capture::*, jobs::ProcessingOwnership, meeting::*,
    processing::*, processing_control::*, settings::*, speakers::*, *,
};
use jesinia_database::*;
use jesinia_domain::{
    recognition::{MatchPolicy, ReferenceScoring},
    *,
};
use jesinia_infrastructure::{
    audio::LocalAudioIdentity, jobs::FileProcessingOwnership, native::NativeBridge,
};
use serde_json::json;
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
#[derive(Default)]
struct Models {
    revision: Mutex<String>,
    wrong: AtomicBool,
    missing: AtomicBool,
    /// Holds the next readiness check until released.
    stall: AtomicBool,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
    meeting_asr: Mutex<Option<String>>,
    embedding: Mutex<Option<String>>,
    residency: Mutex<DictationResidency>,
}
#[async_trait]
impl LocalModels for Models {
    async fn selection(&self) -> Result<ModelSelection, CapabilityError> {
        Ok(ModelSelection {
            asr: "asr".into(),
            diarization: "diari".into(),
            embedding: self
                .embedding
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| "embed".into()),
            meeting_asr: self.meeting_asr.lock().unwrap().clone(),
            dictation_residency: *self.residency.lock().unwrap(),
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
        panic!("no implicit download")
    }
    async fn remove(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }
    async fn verify(&self, id: &str) -> Result<ModelInfo, CapabilityError> {
        if self.stall.swap(false, Ordering::SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
        }
        Ok(ModelInfo {
            id: id.into(),
            category: if id.starts_with("asr") || self.wrong.load(Ordering::SeqCst) {
                "asr"
            } else {
                "diarization"
            }
            .into(),
            revision: self.revision.lock().unwrap().clone(),
            installed: !self.missing.load(Ordering::SeqCst),
            verified: !self.missing.load(Ordering::SeqCst),
            bytes: Some(1),
            license: "fixture".into(),
            path: None,
            experimental_word_timestamps: false,
            detail: json!({"provides_voice_embeddings":id=="embed" || id==REDIMNET2_B2 || id=="speakrs-community-1-cpu"}),
        })
    }
}
#[derive(Default)]
struct Engine {
    calls: Mutex<Vec<(String, String)>>,
    fail: Mutex<Option<String>>,
    embeddings: AtomicUsize,
    embedded_with: Mutex<Vec<String>>,
    fail_embedding: AtomicUsize,
    stall_embedding: AtomicUsize,
    yielding_embeddings: AtomicUsize,
    priorities: Mutex<Vec<ModelPriority>>,
    meetings: Mutex<Vec<bool>>,
    residencies: Mutex<Vec<DictationResidency>>,
    warmed: Mutex<Vec<String>>,
    delay: AtomicBool,
    stall_next: AtomicBool,
    alternate_speaker: AtomicBool,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait]
impl SpeechProcessing for Engine {
    async fn warm_dictation(&self, model: &str) -> Result<PreloadState, CapabilityError> {
        self.warmed.lock().unwrap().push(model.into());
        Ok(PreloadState::Loaded)
    }
    fn set_dictation_residency(&self, _: &str, residency: DictationResidency) {
        self.residencies.lock().unwrap().push(residency);
    }
    async fn process_controlled(
        &self,
        request: &RunProcessingInput,
        track: &AudioTrack,
        run: &ProcessingRun,
        control: ProcessingControl,
    ) -> Result<EngineOutput, CapabilityError> {
        self.priorities.lock().unwrap().push(control.priority());
        self.meetings.lock().unwrap().push(control.is_meeting());
        self.process(request, track, run).await
    }
    async fn process(
        &self,
        request: &RunProcessingInput,
        track: &AudioTrack,
        run: &ProcessingRun,
    ) -> Result<EngineOutput, CapabilityError> {
        self.calls
            .lock()
            .unwrap()
            .push((track.id.clone(), request.model.clone()));
        if self.stall_next.swap(false, Ordering::SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
        }
        if self.delay.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        }
        if self.fail.lock().unwrap().as_ref() == Some(&format!("{}:{}", track.id, request.model)) {
            return Err(CapabilityError::message("fixture failure"));
        }
        let hash = LocalAudioIdentity
            .identify(Path::new(&track.path))
            .await?
            .sha256;
        let offset = track.start_offset_ms.unwrap();
        Ok(EngineOutput {
            segments: if request.model.starts_with("asr") {
                vec![TranscriptSegment {
                    id: format!("{}-s", run.id),
                    recording_id: run.recording_id.clone(),
                    run_id: run.id.clone(),
                    track_id: Some(track.id.clone()),
                    ordinal: 0,
                    start_ms: Some(offset + 500),
                    end_ms: Some(offset + 7500),
                    text: "Synthetic words".into(),
                    speaker_claim: None,
                    evidence: json!({"local_start_ms":500,"local_end_ms":7500}),
                }]
            } else {
                vec![]
            },
            intervals: if request.model == "diari" {
                vec![SpeakerInterval {
                    start_ms: offset,
                    end_ms: offset + 8000,
                    speaker: if self.alternate_speaker.load(Ordering::SeqCst) {
                        "anonymous-preview"
                    } else {
                        "anonymous-0"
                    }
                    .into(),
                    track_id: Some(track.id.clone()),
                }]
            } else {
                vec![]
            },
            raw: json!({"synthetic":true}),
            metrics: json!({"source_sha256":hash}),
        })
    }
}
#[async_trait]
impl VoiceEmbeddings for Engine {
    async fn embed(&self, request: &EmbeddingRequest) -> Result<EmbeddingOutput, CapabilityError> {
        self.yielding_embeddings
            .fetch_add(request.yields_to_dictation.into(), Ordering::SeqCst);
        let call = self.embeddings.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail_embedding.load(Ordering::SeqCst) == call {
            return Err(CapabilityError::message("fixture embedding failure"));
        }
        if self.stall_embedding.load(Ordering::SeqCst) == call {
            self.started.notify_one();
            self.release.notified().await;
        }
        self.embedded_with
            .lock()
            .unwrap()
            .push(request.model.clone());
        Ok(EmbeddingOutput {
            model: if request.model == REDIMNET2_B2 {
                REDIMNET2_B2
            } else {
                "fixture-space"
            }
            .into(),
            revision: "1".into(),
            vector: vec![1., 0.],
            metrics: json!({"synthetic":true}),
        })
    }
}
struct Fixture {
    tmp: tempfile::TempDir,
    store: Arc<SqliteStore>,
    models: Arc<Models>,
    engine: Arc<Engine>,
    ownership: Arc<FileProcessingOwnership>,
    processing: Arc<ProcessingService>,
    analysis: Arc<MeetingAnalysisService>,
    bundle: ImportBundle,
}
impl Fixture {
    async fn new(two: bool, import: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("db");
        create_empty(&db).await.unwrap();
        migrate(&db).await.unwrap();
        let store = Arc::new(SqliteStore::new(open_existing(&db).await.unwrap()));
        let mut tracks = vec![];
        for (id, offset, kind) in [
            ("system", 0, TrackKind::System),
            ("mic", 1250, TrackKind::Microphone),
        ]
        .into_iter()
        .take(if two { 2 } else { 1 })
        {
            let path = tmp.path().join(id);
            std::fs::write(&path, b"synthetic audio fixture, not real speech").unwrap();
            let identity = LocalAudioIdentity.identify(&path).await.unwrap();
            tracks.push(AudioTrack {
                id: id.into(),
                recording_id: "r".into(),
                kind,
                path: path.to_string_lossy().into(),
                start_offset_ms: Some(offset),
                sample_rate: Some(16000),
                duration_ms: Some(8000),
                available: true,
                size_bytes: Some(identity.size_bytes),
                modified_unix_ms: Some(identity.modified_unix_ms),
                provenance: json!({"content_sha256":identity.sha256}),
            });
        }
        let bundle = ImportBundle {
            recording: Recording {
                id: "r".into(),
                source_key: "fixture:r".into(),
                source_kind: "meeting".into(),
                source_title: "Synthetic meeting".into(),
                title_override: Some("My title".into()),
                generated_title: None,
                created_at: now(),
                duration_ms: Some(9250),
                metadata: json!({"original":true}),
            },
            tracks,
            segments: vec![TranscriptSegment {
                id: "imported".into(),
                recording_id: "r".into(),
                run_id: "import:r".into(),
                track_id: None,
                ordinal: 0,
                start_ms: None,
                end_ms: None,
                text: "Imported baseline".into(),
                speaker_claim: None,
                evidence: json!({}),
            }],
            original: json!({"preserved":true}),
            warnings: vec![],
        };
        if import {
            store.import(&bundle).await.unwrap();
        }
        let models = Arc::new(Models {
            revision: Mutex::new("1".into()),
            wrong: AtomicBool::new(false),
            missing: AtomicBool::new(false),
            stall: AtomicBool::new(false),
            started: Default::default(),
            release: Default::default(),
            meeting_asr: Mutex::new(None),
            embedding: Mutex::new(None),
            residency: Default::default(),
        });
        let engine = Arc::new(Engine::default());
        let ownership = Arc::new(FileProcessingOwnership::for_database(&db).unwrap());
        let processing = Arc::new(ProcessingService::new(
            store.clone(),
            store.clone(),
            models.clone(),
            engine.clone(),
            store.clone(),
            ownership.clone(),
            store.clone(),
        ));
        let speakers = Arc::new(SpeakerService::new(
            store.clone(),
            store.clone(),
            store.clone(),
            engine.clone(),
            models.clone(),
            store.clone(),
            Arc::new(jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(&db)),
            Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
        ));
        let analysis = Arc::new(MeetingAnalysisService::new(
            store.clone(),
            store.clone(),
            processing.clone(),
            speakers,
            models.clone(),
            Arc::new(LocalAudioIdentity),
            ownership.clone(),
        ));
        Self {
            tmp,
            store,
            models,
            engine,
            ownership,
            processing,
            analysis,
            bundle,
        }
    }
    async fn import_without_transcript(&self) {
        let mut bundle = self.bundle.clone();
        bundle.segments.clear();
        self.store.import(&bundle).await.unwrap();
    }
    fn input(&self) -> AnalyzeMeetingInput {
        AnalyzeMeetingInput {
            recording_id: "r".into(),
            matching_policy: None,
            new_run: false,
        }
    }
    fn meeting(&self) -> MeetingService {
        self.meeting_with_capture(Arc::new(CaptureService::new(
            Arc::new(Capture {
                bundle: self.bundle.clone(),
            }),
            self.store.clone(),
        )))
    }
    fn meeting_with_capture(&self, capture: Arc<CaptureService>) -> MeetingService {
        MeetingService::new(
            capture,
            self.store.clone(),
            self.store.clone(),
            self.models.clone(),
            self.processing.clone(),
            self.ownership.clone(),
        )
        .with_analysis(self.analysis.clone())
    }

    fn native_capture(&self) -> Arc<CaptureService> {
        use jesinia_infrastructure::cleanup::{GuardedAudioWrites, StorageGate};
        use std::os::unix::fs::PermissionsExt;

        let bridge = self.tmp.path().join("fixture-bridge");
        std::fs::write(
            &bridge,
            include_str!("../../../scripts/fixtures/meeting-capture.sh"),
        )
        .unwrap();
        std::fs::set_permissions(&bridge, std::fs::Permissions::from_mode(0o700)).unwrap();
        Arc::new(CaptureService::new(
            Arc::new(NativeBridge::new(bridge, self.tmp.path().to_owned())),
            Arc::new(GuardedAudioWrites {
                gate: StorageGate::for_database(&self.tmp.path().join("db")).unwrap(),
                library: self.store.clone(),
                locations: self.store.clone(),
            }),
        ))
    }
}

fn native_meeting_input(microphone: bool, analysis: bool) -> RecordMeetingInput {
    RecordMeetingInput {
        capture: CaptureRecordingInput {
            microphone_uid: microphone.then(|| "fixture-mic".into()),
            backup_microphone_uid: None,
            system_audio: true,
            title: "Fixture".into(),
            duration: jesinia_application::capture::CaptureDuration::Timed { maximum_seconds: 1 },
            app_fallback_title: false,
            final_transcription: None,
            release: None,
        },
        transcribe_after_stop: true,
        analyze_speakers: analysis,
        recognition: None,
    }
}

#[tokio::test]
async fn capture_and_save_returns_durable_evidence_before_inference() {
    use std::{fs::File, time::Duration};
    use tokio::time::timeout;

    let f = Fixture::new(false, false).await;
    f.choose_meeting_model(Some("asr-meet"));
    f.engine.stall_next.store(true, Ordering::SeqCst);
    let service = Arc::new(f.meeting_with_capture(f.native_capture()));
    let saved = timeout(
        Duration::from_secs(10),
        service.capture_and_save(
            native_meeting_input(false, true),
            Arc::new(AtomicBool::new(true)),
        ),
    )
    .await
    .expect("save must return without releasing inference")
    .unwrap();
    assert!(saved.pending_work);
    assert_eq!(
        saved.stop_reason,
        Some(jesinia_application::capture::CaptureStopReason::UserStop)
    );
    assert!(saved.warnings.is_empty());
    assert!(f.engine.calls.lock().unwrap().is_empty());

    let read_pool = open_existing(&f.tmp.path().join("db")).await.unwrap();
    let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous")
        .fetch_one(&read_pool)
        .await
        .unwrap();
    assert!(synchronous >= 2, "capture commits require SQLite FULL sync");
    let reader = SqliteStore::new(read_pool);
    let detail = reader.detail(&saved.recording_id).await.unwrap().unwrap();
    assert_eq!(
        detail.recording.metadata["capture"]["stop_reason"],
        "user_stop"
    );
    assert!(detail.runs.is_empty());
    assert_eq!(detail.recording.title(), "Fixture");
    assert_eq!(detail.tracks.len(), 1);
    let track = &detail.tracks[0];
    assert_eq!(track.kind, TrackKind::System);
    let bytes = std::fs::read(&track.path).unwrap();
    assert_eq!((&bytes[..4], bytes.len()), (b"RIFF".as_slice(), 256044));
    assert_eq!(track.duration_ms, Some(8000));
    let pending = service.pending().await.unwrap();
    let [plan] = pending.as_slice() else {
        panic!("expected exactly one saved plan");
    };
    assert_eq!(
        detail.recording.metadata["meeting_finalization"],
        json!(plan)
    );
    assert_eq!(plan.recording_id, saved.recording_id);
    assert_eq!(plan.status, "pending");
    assert_eq!(plan.attempts, 0);
    assert_eq!(plan.track_ids.as_slice(), std::slice::from_ref(&track.id));
    assert_eq!(
        (plan.model.as_str(), plan.model_revision.as_str()),
        ("asr-meet", "1")
    );
    let recipe = plan.speaker_analysis.as_ref().unwrap();
    assert_eq!(recipe.asr.id, plan.model);
    assert_eq!(recipe.asr.revision, plan.model_revision);
    assert_eq!(
        (
            recipe.diarization.id.as_str(),
            recipe.diarization.revision.as_str()
        ),
        ("diari", "1")
    );

    f.choose_meeting_model(Some("asr-later"));
    let worker = tokio::spawn({
        let service = service.clone();
        let id = saved.recording_id.clone();
        async move {
            service
                .finalize(FinalizeMeetingInput { id, model: None })
                .await
        }
    });
    timeout(Duration::from_secs(10), f.engine.started.notified())
        .await
        .expect("pinned inference did not start");
    assert!(!worker.is_finished());
    assert!(
        f.engine
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|(_, m)| m == "asr-meet")
    );
    let lock = File::options()
        .read(true)
        .write(true)
        .open(f.tmp.path().join("capture.lock"))
        .unwrap();
    lock.try_lock()
        .expect("capture lease must be free during inference");
    drop(lock);
    let running = reader.detail(&saved.recording_id).await.unwrap().unwrap();
    let checkpoint: MeetingFinalization =
        serde_json::from_value(running.recording.metadata["meeting_finalization"].clone()).unwrap();
    assert_eq!(checkpoint.id, plan.id);
    assert_eq!(checkpoint.model_revision, plan.model_revision);
    assert_eq!(checkpoint.speaker_analysis, plan.speaker_analysis);
    assert_eq!(running.runs[0].status, "running");
    assert_eq!(running.runs[0].model, plan.model);
    assert_eq!(running.runs[0].model_revision, plan.model_revision);
    assert_eq!(std::fs::read(&running.tracks[0].path).unwrap(), bytes);
    f.engine.release.notify_one();
    let completed = timeout(Duration::from_secs(10), worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(completed.status, "completed");
    assert_eq!(completed.id, plan.id);
    assert_eq!(
        f.models_used(),
        [used("asr-meet", true), used("diari", true)]
    );
}

#[tokio::test]
async fn failed_capture_import_leaves_recoverable_audio_without_publishing_a_recording() {
    let f = Fixture::new(false, false).await;
    let pool = open_existing(&f.tmp.path().join("db")).await.unwrap();
    sqlx::query("CREATE TRIGGER reject_track BEFORE INSERT ON tracks BEGIN SELECT RAISE(ABORT, 'injected track import failure'); END")
        .execute(&pool).await.unwrap();
    let capture = f.native_capture();
    let service = f.meeting_with_capture(capture.clone());
    let error = service
        .capture_and_save(
            native_meeting_input(false, true),
            Arc::new(AtomicBool::new(true)),
        )
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "persistence");
    assert!(error.to_string().contains("injected track import failure"));
    let reader = SqliteStore::new(pool.clone());
    assert!(reader.list(None).await.unwrap().is_empty());
    assert!(service.pending().await.unwrap().is_empty());
    assert!(f.engine.calls.lock().unwrap().is_empty());

    let directory = std::fs::read_dir(f.tmp.path().join("captures"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        std::fs::metadata(directory.join("system-raw.caf"))
            .unwrap()
            .len(),
        256044
    );
    let session: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.join("session.json")).unwrap()).unwrap();
    sqlx::query("DROP TRIGGER reject_track")
        .execute(&pool)
        .await
        .unwrap();
    let recovery = CaptureRecoveryService::new(
        Arc::new(NativeBridge::new("unused".into(), f.tmp.path().into())),
        Arc::new(reader.clone()),
        Arc::new(reader.clone()),
        Arc::new(reader.clone()),
    );
    let RecoveredCapture::Imported { bundle: recovered } =
        recovery.recover_directory(&directory).await.unwrap()
    else {
        panic!("expected the rolled-back capture to be imported");
    };
    let plan = service.pending().await.unwrap().pop().unwrap();
    assert_eq!(plan.id, session["final_transcription"]["id"]);
    assert_eq!(plan.recording_id, recovered.recording.id);
    assert_eq!(
        plan.speaker_analysis.map(|recipe| json!(recipe)).unwrap(),
        session["final_transcription"]["speaker_analysis"]
    );
    assert_eq!(recovered.recording.metadata["state"], "recovered_partial");
    assert!(
        recovered
            .tracks
            .iter()
            .any(|track| track.kind == TrackKind::System && track.available)
    );
    assert!(reader.detail(&plan.recording_id).await.unwrap().is_some());
    assert!(f.engine.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn synchronous_record_retains_partial_capture_and_reports_the_missing_source() {
    let f = Fixture::new(false, false).await;
    let service = f.meeting_with_capture(f.native_capture());
    let error = service
        .record(
            native_meeting_input(true, false),
            Arc::new(AtomicBool::new(true)),
        )
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "incomplete");
    let id = error.retained_recording_id().unwrap();
    let detail = f.store.detail(id).await.unwrap().unwrap();
    assert_eq!(
        detail.recording.metadata["state"],
        "partial_needs_inspection"
    );
    let microphone = detail
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Microphone)
        .unwrap();
    assert!(!microphone.available);
    assert_eq!(microphone.start_offset_ms, None);
    let system = detail
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::System)
        .unwrap();
    assert!(system.available);
    let plan = service.pending().await.unwrap().pop().unwrap();
    assert_eq!(plan.recording_id, id);
    assert_eq!(plan.track_ids.len(), 2);
    assert!(plan.track_ids.contains(&microphone.id));
    assert_eq!(
        plan.failures[0].track_id.as_deref(),
        Some(microphone.id.as_str())
    );
    assert_eq!(plan.completed[0].track_id, system.id);
    assert_eq!(
        *f.engine.calls.lock().unwrap(),
        [(system.id.clone(), "asr".into())]
    );
}
#[tokio::test]
async fn anonymous_analysis_preserves_evidence_and_is_idempotent() {
    let f = Fixture::new(true, false).await;
    f.import_without_transcript().await;
    let done = f.analysis.analyze(f.input()).await.unwrap();
    assert_eq!(done.status, "completed");
    assert_eq!(done.candidates.len(), 2);
    assert!(done.suggestions.is_empty());
    assert_eq!(f.engine.embeddings.load(Ordering::SeqCst), 0);
    assert_eq!(f.engine.calls.lock().unwrap().len(), 4);
    let d = f.store.detail("r").await.unwrap().unwrap();
    assert_eq!(d.recording.title(), "My title");
    assert_eq!(d.recording.metadata["original"], true);
    assert_eq!(d.segments.len(), 2);
    assert_eq!(d.segments[1].start_ms, Some(1750));
    assert_eq!(f.analysis.analyze(f.input()).await.unwrap().id, done.id);
    assert_eq!(f.engine.calls.lock().unwrap().len(), 4);
    assert!(f.store.examples(None).await.unwrap().is_empty());
    // Completed receipts are verified rather than trusted JSON.
    let mut forged = done.clone();
    forged.sources[0].diarization = Some("absent".into());
    assert!(
        f.store
            .replace_analysis(Some(&done), &forged)
            .await
            .unwrap()
    );
    assert!(matches!(
        f.analysis.analyze(f.input()).await,
        Err(AnalyzeMeetingError::Conflict(_))
    ));
}
#[tokio::test]
async fn only_the_runs_of_an_analysis_give_way_to_dictation() {
    let f = Fixture::new(false, false).await;
    f.import_without_transcript().await;
    f.analysis.analyze(f.input()).await.unwrap();
    let standalone = RunProcessingInput {
        recording_id: "r".into(),
        track_id: "system".into(),
        model: "asr".into(),
        word_timestamps: false,
        start_ms: 0,
        duration_ms: None,
    };
    f.processing.run(standalone).await.unwrap();
    assert_eq!(
        *f.engine.priorities.lock().unwrap(),
        [
            ModelPriority::Background,
            ModelPriority::Background,
            ModelPriority::Standalone
        ]
    );
}
#[tokio::test]
async fn partial_source_resume_keeps_coherent_publication_and_no_duplicate_completed_work() {
    let f = Fixture::new(true, true).await;
    *f.engine.fail.lock().unwrap() = Some("system:asr".into());
    let Err(AnalyzeMeetingError::Incomplete(failed)) = f.analysis.analyze(f.input()).await else {
        panic!("expected retained failure")
    };
    assert_eq!(failed.status, "failed");
    assert!(failed.sources[0].transcription.is_some());
    assert_eq!(
        f.store.detail("r").await.unwrap().unwrap().segments[0].id,
        "imported"
    );
    *f.engine.fail.lock().unwrap() = None;
    let detail = f.store.detail("r").await.unwrap().unwrap();
    let failed_run = detail.runs.iter().find(|r| r.status == "failed").unwrap();
    let retried = f.processing.retry(&failed_run.id).await.unwrap();
    assert_eq!(retried.configuration["meeting_analysis_id"], failed.id);
    let done = f.analysis.analyze(f.input()).await.unwrap();
    assert_eq!(done.id, failed.id);
    assert_eq!(
        f.engine
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, m)| t == "mic" && m == "asr")
            .count(),
        1
    );
    let detail = f.store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.segments, f.bundle.segments);
    use jesinia_application::transcripts::{CandidateState, TranscriptCandidateQueries};
    let candidate = f.store.transcript_candidate("r").await.unwrap().unwrap();
    assert_eq!(candidate.state, CandidateState::Ready);
    assert_eq!(
        retried.configuration["transcript_candidate"]["candidate_id"],
        candidate.id
    );
    assert_eq!(retried.configuration["retry_of_run_id"], failed_run.id);
    assert!(
        f.store
            .list(Some("Synthetic words"))
            .await
            .unwrap()
            .is_empty()
    );
    let library = LibraryService::new(
        f.store.clone(),
        f.store.clone(),
        Arc::new(jesinia_infrastructure::artifacts::MacParakeetArtifacts),
    );
    assert_eq!(
        library.export_text("r").await.unwrap().trim(),
        "Imported baseline"
    );
    // A stale writer cannot replace a newer checkpoint.
    assert!(
        !f.store
            .replace_analysis(Some(&failed), &done)
            .await
            .unwrap()
    );
}
#[tokio::test]
async fn explicit_matching_stays_unknown_and_never_enrolls_predictions() {
    let f = Fixture::new(false, true).await;
    let mut input = f.input();
    input.matching_policy = Some(MatchPolicy {
        minimum_score: 0.8,
        minimum_margin: 0.1,
        minimum_examples: 2,
    });
    let done = f.analysis.analyze(input.clone()).await.unwrap();
    assert_eq!(done.suggestions.len(), 1);
    assert_eq!(f.engine.embeddings.load(Ordering::SeqCst), 1);
    let suggestions = f.store.suggestions(Some("r")).await.unwrap();
    assert_eq!(suggestions.len(), 1);
    assert!(suggestions[0].decision.suggested_profile.is_none());
    // Manual receipts keep their saved shape and reason.
    let receipt = json!(suggestions[0]);
    assert!(receipt.get("recognition").is_none());
    assert_eq!(
        receipt["decision"]["reason"],
        "unknown_insufficient_or_ambiguous_evidence"
    );
    assert!(f.store.examples(None).await.unwrap().is_empty());
    assert_eq!(f.analysis.analyze(input).await.unwrap().id, done.id);
    assert_eq!(f.engine.embeddings.load(Ordering::SeqCst), 1);
    // Simulate a crash after suggestion persistence but before the final checkpoint.
    let mut interrupted = done.clone();
    interrupted.status = "failed".into();
    interrupted.suggestions.clear();
    assert!(
        f.store
            .replace_analysis(Some(&done), &interrupted)
            .await
            .unwrap()
    );
    assert_eq!(
        f.analysis
            .analyze(f.input())
            .await
            .unwrap()
            .suggestions
            .len(),
        1
    );
    assert_eq!(f.engine.embeddings.load(Ordering::SeqCst), 1);
    let mut input = f.input();
    input.matching_policy = Some(MatchPolicy {
        minimum_score: 0.9,
        minimum_margin: 0.1,
        minimum_examples: 2,
    });
    assert!(matches!(
        f.analysis.analyze(input).await,
        Err(AnalyzeMeetingError::Conflict(_))
    ));
}
#[tokio::test]
async fn new_analysis_archives_receipt_and_keeps_corrections_and_original_runs() {
    let f = Fixture::new(false, false).await;
    f.import_without_transcript().await;
    let first = f.analysis.analyze(f.input()).await.unwrap();
    let d = f.store.detail("r").await.unwrap().unwrap();
    let segment = &d.segments[0];
    f.store
        .correct(
            &Correction {
                id: "correction".into(),
                segment_id: segment.id.clone(),
                profile_id: None,
                replacement_text: Some("Human words".into()),
                action: "text".into(),
                created_at: now(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    let mut input = f.input();
    input.new_run = true;
    let next = f.analysis.analyze(input).await.unwrap();
    assert_ne!(first.id, next.id);
    assert_eq!(
        next.sources[0].transcription,
        first.sources[0].transcription
    );
    let d = f.store.detail("r").await.unwrap().unwrap();
    assert_eq!(d.runs.len(), 3);
    assert_eq!(d.corrections.len(), 1);
    assert_eq!(d.recording.metadata["analysis_history"][0]["id"], first.id);
    assert_eq!(d.recording.title(), "My title");
}
#[tokio::test]
async fn source_and_model_changes_refuse_resume() {
    let f = Fixture::new(false, true).await;
    *f.engine.fail.lock().unwrap() = Some("system:diari".into());
    assert!(f.analysis.analyze(f.input()).await.is_err());
    *f.models.revision.lock().unwrap() = "2".into();
    assert!(matches!(
        f.analysis.analyze(f.input()).await,
        Err(AnalyzeMeetingError::Conflict(_))
    ));
    *f.models.revision.lock().unwrap() = "1".into();
    std::fs::write(&f.bundle.tracks[0].path, b"replaced").unwrap();
    assert!(matches!(
        f.analysis.analyze(f.input()).await,
        Err(AnalyzeMeetingError::Conflict(_))
    ));
}
#[tokio::test]
async fn workflow_lease_survives_caller_abort_and_excludes_other_controller() {
    let f = Fixture::new(false, true).await;
    f.engine.delay.store(true, Ordering::SeqCst);
    let service = f.analysis.clone();
    let input = f.input();
    let caller = tokio::spawn(async move { service.analyze(input).await });
    while f.engine.calls.lock().unwrap().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    caller.abort();
    assert!(matches!(
        f.analysis.analyze(f.input()).await,
        Err(AnalyzeMeetingError::Conflict(_))
    ));
    for _ in 0..100 {
        if f.analysis
            .show("r")
            .await
            .unwrap()
            .is_some_and(|p| p.status == "completed")
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("owned workflow did not settle");
}
struct FixtureCaptureLease;
impl CaptureLease for FixtureCaptureLease {}

struct Capture {
    bundle: ImportBundle,
}
#[async_trait]
impl AudioCapture for Capture {
    fn current_status(&self) -> serde_json::Value {
        json!({})
    }
    async fn devices(&self) -> Result<serde_json::Value, CapabilityError> {
        Ok(json!({}))
    }
    async fn permissions(&self) -> Result<serde_json::Value, CapabilityError> {
        Ok(json!({}))
    }
    async fn record(
        &self,
        request: &CaptureRecordingInput,
        _: Arc<AtomicBool>,
    ) -> Result<jesinia_application::capture::CapturedAudio, CapabilityError> {
        assert!(
            request
                .final_transcription
                .as_ref()
                .unwrap()
                .speaker_analysis
                .is_some()
        );
        Ok(jesinia_application::capture::CapturedAudio {
            bundle: self.bundle.clone(),
            lease: Box::new(FixtureCaptureLease),
        })
    }
}
#[tokio::test]
async fn after_stop_intent_preflights_and_completes_shared_workflow() {
    let f = Fixture::new(false, false).await;
    f.choose_meeting_model(Some("asr-meet"));
    let service = f.meeting();
    let report = service
        .record(
            RecordMeetingInput {
                capture: CaptureRecordingInput {
                    microphone_uid: None,
                    backup_microphone_uid: None,
                    system_audio: true,
                    title: "Synthetic meeting".into(),
                    duration: jesinia_application::capture::CaptureDuration::Timed {
                        maximum_seconds: 1,
                    },
                    app_fallback_title: false,
                    final_transcription: None,
                    release: None,
                },
                transcribe_after_stop: true,
                analyze_speakers: true,
                recognition: None,
            },
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
    assert_eq!(report.finalization.unwrap().status, "completed");
    assert_eq!(
        f.analysis.show("r").await.unwrap().unwrap().status,
        "completed"
    );
    assert!(service.pending().await.unwrap().is_empty());
    // The existing pinned ASR is reused.
    assert_eq!(
        f.models_used(),
        [used("asr-meet", true), used("diari", true)]
    );
    assert_eq!(
        service
            .finalize(FinalizeMeetingInput {
                id: "r".into(),
                model: None
            })
            .await
            .unwrap()
            .status,
        "completed"
    );
    assert_eq!(f.engine.calls.lock().unwrap().len(), 2);
    assert!(f.tmp.path().exists());
}
#[tokio::test]
async fn after_stop_analysis_failure_can_resume_through_finalization() {
    let f = Fixture::new(false, false).await;
    *f.engine.fail.lock().unwrap() = Some("system:diari".into());
    let service = f.meeting();
    let error = service
        .record(
            RecordMeetingInput {
                capture: CaptureRecordingInput {
                    microphone_uid: None,
                    backup_microphone_uid: None,
                    system_audio: true,
                    title: "Synthetic meeting".into(),
                    duration: jesinia_application::capture::CaptureDuration::Timed {
                        maximum_seconds: 1,
                    },
                    app_fallback_title: false,
                    final_transcription: None,
                    release: None,
                },
                transcribe_after_stop: true,
                analyze_speakers: true,
                recognition: None,
            },
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap_err();
    assert_eq!(error.retained_recording_id(), Some("r"));
    assert_eq!(service.pending().await.unwrap().len(), 1);
    *f.engine.fail.lock().unwrap() = None;
    service
        .finalize(FinalizeMeetingInput {
            id: "r".into(),
            model: None,
        })
        .await
        .unwrap();
    assert!(service.pending().await.unwrap().is_empty());
    assert_eq!(
        f.engine
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, m)| m == "asr")
            .count(),
        1
    );
}
#[tokio::test]
async fn review_comparison_reads_verified_clips_and_saves_nothing() {
    let f = Fixture::new(false, true).await;
    let db = f.tmp.path().join("db");
    let speakers = SpeakerService::new(
        f.store.clone(),
        f.store.clone(),
        f.store.clone(),
        f.engine.clone(),
        f.models.clone(),
        f.store.clone(),
        Arc::new(jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(&db)),
        Arc::new(LocalAudioIdentity),
    );
    f.store
        .create_profile(&SpeakerProfile {
            id: "fixture-person".into(),
            name: "Synthetic identity".into(),
            created_at: now(),
        })
        .await
        .unwrap();
    let mut reference = voice("first", "r", "system", [1., 0.]);
    reference.track_id = "system".into();
    reference.model = "wespeaker-voxceleb-resnet34".into();
    f.store.enroll(&reference).await.unwrap();
    let input = |start_ms: i64, track: &str| CompareForReviewInput {
        recording_id: "r".into(),
        track_id: track.into(),
        start_ms,
        end_ms: start_ms + 4000,
        embedding: EmbeddingOutput {
            model: "wespeaker-voxceleb-resnet34".into(),
            revision: "1".into(),
            vector: vec![0.81, 0.59],
            metrics: json!({}),
        },
    };
    let mut borderline = input(4000, "system");
    borderline.embedding.vector = vec![0.8, 0.6];
    let result = speakers.compare_for_review(borderline).await.unwrap();
    assert!(result.decision.candidates[0].score < 0.80);
    assert_eq!(result.unresolved, Some(ReviewUnresolved::BelowScore));
    let later = speakers
        .compare_for_review(input(4000, "system"))
        .await
        .unwrap();
    assert_eq!(later.unresolved, None);
    assert_eq!(
        later.decision.suggested_profile.as_deref(),
        Some("fixture-person")
    );
    let same = speakers
        .compare_for_review(input(0, "system"))
        .await
        .unwrap();
    assert_eq!(same.unresolved, Some(ReviewUnresolved::ReferencesExcluded));
    assert_eq!(
        speakers
            .compare_for_review(input(0, "absent"))
            .await
            .unwrap_err()
            .kind(),
        "not_found"
    );
    assert!(f.store.suggestions(None).await.unwrap().is_empty());
    assert_eq!(f.store.examples(None).await.unwrap().len(), 1);
    assert!(
        f.store
            .detail("r")
            .await
            .unwrap()
            .unwrap()
            .corrections
            .is_empty()
    );
}
#[tokio::test]
async fn explicit_matching_can_suggest_fixture_identity_without_creating_more_examples() {
    let f = Fixture::new(false, true).await;
    f.store
        .create_profile(&SpeakerProfile {
            id: "fixture-person".into(),
            name: "Synthetic identity".into(),
            created_at: now(),
        })
        .await
        .unwrap();
    for n in 0..2 {
        f.store
            .enroll(&VoiceExample {
                id: format!("reference-{n}"),
                profile_id: "fixture-person".into(),
                recording_id: "r".into(),
                track_id: "system".into(),
                start_ms: n * 4000,
                end_ms: n * 4000 + 4000,
                model: "fixture-space".into(),
                revision: "1".into(),
                capture_domain: "system".into(),
                vector: vec![1., 0.],
                verified_at: now(),
            })
            .await
            .unwrap();
    }
    let mut input = f.input();
    input.matching_policy = Some(MatchPolicy {
        minimum_score: 0.8,
        minimum_margin: 0.1,
        minimum_examples: 2,
    });
    let done = f.analysis.analyze(input).await.unwrap();
    assert_eq!(done.suggestions.len(), 1);
    // Analysis gives way to dictation when it embeds.
    assert_eq!(f.engine.yielding_embeddings.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.store.suggestions(Some("r")).await.unwrap()[0]
            .decision
            .suggested_profile
            .as_deref(),
        Some("fixture-person")
    );
    assert_eq!(f.store.examples(None).await.unwrap().len(), 2);
}
#[tokio::test]
async fn wrong_model_role_refuses_capture_and_pending_analysis_protects_processing_files() {
    use jesinia_application::storage::StorageQueries;
    let f = Fixture::new(false, false).await;
    f.models.wrong.store(true, Ordering::SeqCst);
    assert!(
        f.meeting()
            .record(
                RecordMeetingInput {
                    capture: CaptureRecordingInput {
                        microphone_uid: None,
                        backup_microphone_uid: None,
                        system_audio: true,
                        title: "Synthetic meeting".into(),
                        duration: jesinia_application::capture::CaptureDuration::Timed {
                            maximum_seconds: 1
                        },
                        app_fallback_title: false,
                        final_transcription: None,
                        release: None,
                    },
                    transcribe_after_stop: true,
                    analyze_speakers: true,
                    recognition: None,
                },
                Arc::new(AtomicBool::new(false))
            )
            .await
            .is_err()
    );
    assert!(f.store.list(None).await.unwrap().is_empty());
    assert!(f.engine.calls.lock().unwrap().is_empty());
    f.models.wrong.store(false, Ordering::SeqCst);
    *f.engine.fail.lock().unwrap() = Some("system:diari".into());
    assert!(
        f.meeting()
            .record(
                RecordMeetingInput {
                    capture: CaptureRecordingInput {
                        microphone_uid: None,
                        backup_microphone_uid: None,
                        system_audio: true,
                        title: "Synthetic meeting".into(),
                        duration: jesinia_application::capture::CaptureDuration::Timed {
                            maximum_seconds: 1
                        },
                        app_fallback_title: false,
                        final_transcription: None,
                        release: None,
                    },
                    transcribe_after_stop: true,
                    analyze_speakers: true,
                    recognition: None,
                },
                Arc::new(AtomicBool::new(false))
            )
            .await
            .is_err()
    );
    assert!(
        f.store
            .storage_runs()
            .await
            .unwrap()
            .iter()
            .all(|r| r.pending_meeting)
    );
    *f.engine.fail.lock().unwrap() = None;
    f.meeting()
        .finalize(FinalizeMeetingInput {
            id: "r".into(),
            model: None,
        })
        .await
        .unwrap();
    assert!(
        f.store
            .storage_runs()
            .await
            .unwrap()
            .iter()
            .all(|r| !r.pending_meeting)
    );
}
#[tokio::test]
async fn cancellation_settles_analysis_as_interrupted_and_resume_reuses_prior_work() {
    use jesinia_application::processing_control::RunControlWrites;
    let f = Fixture::new(false, true).await;
    f.engine.delay.store(true, Ordering::SeqCst);
    let analysis = f.analysis.clone();
    let input = f.input();
    let worker = tokio::spawn(async move { analysis.analyze(input).await });
    loop {
        let d = f.store.detail("r").await.unwrap().unwrap();
        if let Some(r) = d.runs.iter().find(|r| r.status == "running") {
            f.store.request_cancellation(&r.id, &now()).await.unwrap();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let Err(AnalyzeMeetingError::Incomplete(receipt)) = worker.await.unwrap() else {
        panic!("expected cancellation")
    };
    assert_eq!(receipt.status, "interrupted");
    f.engine.delay.store(false, Ordering::SeqCst);
    assert_eq!(
        f.analysis.analyze(f.input()).await.unwrap().status,
        "completed"
    );
}
#[tokio::test]
async fn abandoned_source_is_recovered_on_resume_only_after_its_lease_ends() {
    use jesinia_application::{
        jobs::{ProcessingOwnership, ProcessingQueries},
        transcripts::{CandidateRunOwner, TranscriptCandidateWrites},
    };
    let f = Fixture::new(true, false).await;
    f.import_without_transcript().await;
    *f.engine.fail.lock().unwrap() = Some("system:asr".into());
    let Err(AnalyzeMeetingError::Incomplete(plan)) = f.analysis.analyze(f.input()).await else {
        panic!("expected failure")
    };
    let detail = f.store.detail("r").await.unwrap().unwrap();
    let prior = detail
        .runs
        .iter()
        .find(|run| run.status == "failed")
        .unwrap();
    let owner: CandidateRunOwner =
        serde_json::from_value(prior.configuration["transcript_candidate"].clone()).unwrap();
    let mut abandoned = prior.clone();
    abandoned.id = new_id();
    abandoned.status = "running".into();
    abandoned.completed_at = None;
    abandoned.error = None;
    abandoned.configuration["transcript_candidate"] = json!(null);
    let lease = f
        .ownership
        .try_acquire(&abandoned.id)
        .await
        .unwrap()
        .unwrap();
    f.store
        .start_candidate_run(&owner, &abandoned, Some(&prior.id))
        .await
        .unwrap();
    *f.engine.fail.lock().unwrap() = None;
    let calls = f.engine.calls.lock().unwrap().len();
    assert!(matches!(
        f.analysis.analyze(f.input()).await,
        Err(AnalyzeMeetingError::Incomplete(_))
    ));
    assert_eq!(
        f.store.run(&abandoned.id).await.unwrap().unwrap().status,
        "running"
    );
    assert_eq!(f.engine.calls.lock().unwrap().len(), calls);

    drop(lease); // Process died before terminal persistence.
    let resumed = f.analysis.analyze(f.input()).await.unwrap();
    assert_eq!(resumed.id, plan.id);
    assert_eq!(
        resumed.sources[0].transcription,
        plan.sources[0].transcription
    );
    let recovered = f.store.run(&abandoned.id).await.unwrap().unwrap();
    assert_eq!(recovered.status, "interrupted");
    assert_eq!(
        recovered.configuration["recovery"]["reason"],
        "owner_lock_available"
    );
    let retried = f
        .store
        .run(resumed.sources[1].transcription.as_deref().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retried.configuration["retry_of_run_id"], abandoned.id);
    assert_eq!(
        retried.configuration["transcript_candidate"],
        recovered.configuration["transcript_candidate"]
    );
    let detail = f.store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.segments.len(), 2);
    assert!(
        detail
            .segments
            .iter()
            .any(|segment| segment.run_id == retried.id)
    );
}

impl Fixture {
    fn models_used(&self) -> Vec<(String, bool)> {
        let calls = self.engine.calls.lock().unwrap();
        let meetings = self.engine.meetings.lock().unwrap();
        calls
            .iter()
            .map(|(_, model)| model.clone())
            .zip(meetings.iter().copied())
            .collect()
    }
    fn choose_meeting_model(&self, id: Option<&str>) {
        *self.models.meeting_asr.lock().unwrap() = id.map(str::to_owned);
    }
}

fn used(model: &str, meeting: bool) -> (String, bool) {
    (model.into(), meeting)
}

#[tokio::test]
async fn meeting_paths_use_the_meeting_model_and_a_saved_plan_stays_pinned() {
    let f = Fixture::new(true, true).await;
    f.choose_meeting_model(Some("asr-meet"));
    *f.engine.fail.lock().unwrap() = Some("mic:asr-meet".into());
    let finalize = || FinalizeMeetingInput {
        id: "r".into(),
        model: None,
    };
    assert!(f.meeting().finalize(finalize()).await.is_err());
    // A later choice does not move the saved plan.
    f.choose_meeting_model(Some("asr-later"));
    *f.engine.fail.lock().unwrap() = None;
    let plan = f.meeting().finalize(finalize()).await.unwrap();
    assert_eq!(plan.model, "asr-meet");
    assert!(
        f.models_used()
            .iter()
            .all(|call| *call == used("asr-meet", true))
    );
}

#[tokio::test]
async fn analysis_and_explicit_retranscription_follow_the_meeting_choice() {
    let f = Fixture::new(false, false).await;
    f.import_without_transcript().await;
    f.choose_meeting_model(Some("asr-meet"));
    let analysis = f.analysis.analyze(f.input()).await.unwrap();
    assert_eq!(analysis.asr.id, "asr-meet");
    assert_eq!(
        f.models_used(),
        [used("asr-meet", true), used("diari", true)]
    );
    f.choose_meeting_model(None);
    f.processing
        .recording(TranscribeRecordingInput {
            id: "r".into(),
            model: "selected-asr".into(),
        })
        .await
        .unwrap();
    assert_eq!(f.models_used().last(), Some(&used("asr", true)));
}

#[tokio::test]
async fn youtube_uses_meeting_weights_without_enabling_meeting_assistance() {
    use jesinia_application::{
        processing::{ProcessingError, TranscribeRecordingError},
        transcripts::TranscriptCandidateQueries,
    };

    let mut f = Fixture::new(false, false).await;
    f.bundle.recording.source_kind = "youtube".into();
    f.store.import(&f.bundle).await.unwrap();
    assert!(!jesinia_application::meeting_assistance::is_meeting(
        &f.bundle.recording
    ));
    for (choice, model, expected) in [
        (Some("asr-meet"), "selected-asr", "asr-meet"),
        (None, "selected-asr", "asr"),
        (Some("asr-meet"), "asr-later", "asr-later"),
    ] {
        f.choose_meeting_model(choice);
        let input = TranscribeRecordingInput {
            id: "r".into(),
            model: model.into(),
        };
        f.processing.recording(input.clone()).await.unwrap();
        assert_eq!(f.models_used().last(), Some(&used(expected, true)));
        let candidate = f.store.transcript_candidate("r").await.unwrap().unwrap();
        assert_eq!(candidate.model, expected);
        let calls = f.models_used();
        assert!(matches!(
            f.processing.recording(input).await,
            Err(TranscribeRecordingError::Processing(
                ProcessingError::Conflict(_)
            ))
        ));
        assert_eq!(f.models_used(), calls);
        assert!(discard_preview(&f.store, "r", &candidate.id).await);
    }
}

#[tokio::test]
async fn files_and_dictations_keep_the_dictation_model() {
    for (kind, capture_mode) in [("file", "meeting"), ("meeting", "dictation")] {
        let mut f = Fixture::new(false, false).await;
        f.bundle.recording.source_kind = kind.into();
        f.bundle.recording.metadata = json!({"capture_mode":capture_mode});
        f.store.import(&f.bundle).await.unwrap();
        f.choose_meeting_model(Some("asr-meet"));
        f.processing
            .recording(TranscribeRecordingInput {
                id: "r".into(),
                model: "selected-asr".into(),
            })
            .await
            .unwrap();
        assert_eq!(f.models_used(), [used("asr", false)], "{kind}");
    }
}

#[tokio::test]
async fn only_always_ready_warms_and_a_local_save_applies_at_once() {
    let f = Fixture::new(false, false).await;
    // The meeting choice never changes what dictation warms.
    f.choose_meeting_model(Some("asr-meet"));
    let processing = f.processing.clone();
    let owner = tokio::spawn(async move { processing.keep_dictation_ready(|_| {}).await });
    // Far shorter than the 30-second healthy refresh.
    let applied = async |expected: DictationResidency| {
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while f.engine.residencies.lock().unwrap().last() != Some(&expected) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    };
    applied(DictationResidency::Always).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(*f.engine.warmed.lock().unwrap(), ["asr"]);
    for residency in [
        DictationResidency::TenMinutes,
        DictationResidency::SaveMemory,
    ] {
        *f.models.residency.lock().unwrap() = residency;
        f.processing.refresh_dictation_residency();
        applied(residency).await;
    }
    assert_eq!(f.engine.warmed.lock().unwrap().len(), 1);
    owner.abort();
}

#[tokio::test]
async fn staged_analysis_runs_embeddings_without_changing_current_attribution_or_corrections() {
    use jesinia_application::transcripts::{CandidateState, TranscriptCandidateQueries};
    let f = Fixture::new(false, false).await;
    f.import_without_transcript().await;
    let first = f.analysis.analyze(f.input()).await.unwrap();
    let library = LibraryService::new(
        f.store.clone(),
        f.store.clone(),
        Arc::new(jesinia_infrastructure::artifacts::MacParakeetArtifacts),
    );
    let published = library.show("r").await.unwrap();
    assert_eq!(published.attributions.len(), 1);
    assert!(
        json!(published.attributions)
            .to_string()
            .contains("anonymous-0")
    );
    f.store
        .correct(
            &Correction {
                id: "manual-text".into(),
                segment_id: published.segments[0].id.clone(),
                profile_id: None,
                replacement_text: Some("Manual Current text".into()),
                action: "text".into(),
                created_at: now(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    let before = library.show("r").await.unwrap();
    f.choose_meeting_model(Some("asr-meet"));
    f.engine.alternate_speaker.store(true, Ordering::SeqCst);
    let mut input = f.input();
    input.new_run = true;
    input.matching_policy = Some(MatchPolicy {
        minimum_score: 0.9,
        minimum_margin: 0.1,
        minimum_examples: 2,
    });
    let preview = f.analysis.analyze(input).await.unwrap();
    assert_ne!(
        preview.sources[0].transcription,
        first.sources[0].transcription
    );
    assert_eq!(preview.suggestions.len(), 1);
    assert_eq!(f.engine.yielding_embeddings.load(Ordering::SeqCst), 1);
    let candidate = f.store.transcript_candidate("r").await.unwrap().unwrap();
    assert_eq!(candidate.state, CandidateState::Ready);
    let after = library.show("r").await.unwrap();
    let diary = after
        .runs
        .iter()
        .find(|run| Some(&run.id) == preview.sources[0].diarization.as_ref())
        .unwrap();
    assert_eq!(diary.result["intervals"][0]["speaker"], "anonymous-preview");
    assert_eq!(
        diary.configuration["attribution_transcription_run_id"],
        json!(preview.sources[0].transcription)
    );
    assert_eq!(before.segments, after.segments);
    assert_eq!(json!(before.attributions), json!(after.attributions));
    assert_eq!(json!(before.corrections), json!(after.corrections));
    assert_eq!(
        library.export_text("r").await.unwrap().trim(),
        "Manual Current text"
    );
}

struct LostAsrCheckpoint {
    store: Arc<SqliteStore>,
    completed_count: usize,
}

#[async_trait]
impl MeetingAnalysisWrites for LostAsrCheckpoint {
    async fn replace_analysis(
        &self,
        prior: Option<&MeetingAnalysis>,
        next: &MeetingAnalysis,
    ) -> Result<bool, PersistenceError> {
        let count = |plan: &MeetingAnalysis| {
            plan.sources
                .iter()
                .filter(|source| source.transcription.is_some())
                .count()
        };
        if prior.is_some_and(|prior| count(prior) < self.completed_count)
            && count(next) == self.completed_count
        {
            return Err(PersistenceError::new(std::io::Error::other(
                "injected lost ASR plan checkpoint",
            )));
        }
        self.store.replace_analysis(prior, next).await
    }
}

#[tokio::test]
async fn analysis_reopens_missing_checkpoints_before_and_after_candidate_consumption() {
    use jesinia_application::transcripts::{
        TranscriptCandidateQueries, TranscriptSelectionQueries,
    };
    for committed in [1, 2] {
        let f = Fixture::new(true, false).await;
        f.import_without_transcript().await;
        let crash = MeetingAnalysisService::new(
            f.store.clone(),
            Arc::new(LostAsrCheckpoint {
                store: f.store.clone(),
                completed_count: committed,
            }),
            f.processing.clone(),
            Arc::new(SpeakerService::new(
                f.store.clone(),
                f.store.clone(),
                f.store.clone(),
                f.engine.clone(),
                f.models.clone(),
                f.store.clone(),
                Arc::new(
                    jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                        &f.tmp.path().join("db"),
                    ),
                ),
                Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
            )),
            f.models.clone(),
            Arc::new(LocalAudioIdentity),
            f.ownership.clone(),
        );
        assert!(crash.analyze(f.input()).await.is_err());
        drop(crash);

        let reopened = Arc::new(SqliteStore::new(
            open_existing(&f.tmp.path().join("db")).await.unwrap(),
        ));
        let detail = reopened.detail("r").await.unwrap().unwrap();
        let plan = f.analysis.show("r").await.unwrap().unwrap();
        assert_eq!(
            plan.sources
                .iter()
                .filter(|source| source.transcription.is_some())
                .count(),
            committed - 1
        );
        assert_eq!(detail.runs.len(), committed);
        let candidate_id = detail.runs[0].configuration["transcript_candidate"]["candidate_id"]
            .as_str()
            .unwrap();
        assert!(detail.runs.iter().all(|run| {
            run.configuration["meeting_analysis_id"] == plan.id
                && run.configuration["transcript_candidate"]["candidate_id"] == candidate_id
        }));
        if committed == 1 {
            let staged = reopened.transcript_candidate("r").await.unwrap().unwrap();
            assert_eq!(staged.id, candidate_id);
            assert!(detail.segments.is_empty());
            assert!(
                reopened
                    .current_candidate_publication("r", candidate_id)
                    .await
                    .unwrap()
                    .is_none()
            );
        } else {
            assert!(reopened.transcript_candidate("r").await.unwrap().is_none());
            assert_eq!(detail.segments.len(), 2);
            assert!(
                reopened
                    .current_candidate_publication("r", candidate_id)
                    .await
                    .unwrap()
                    .is_some()
            );
        }

        let resume = MeetingAnalysisService::new(
            reopened.clone(),
            reopened.clone(),
            f.processing.clone(),
            Arc::new(SpeakerService::new(
                reopened.clone(),
                reopened.clone(),
                reopened.clone(),
                f.engine.clone(),
                f.models.clone(),
                reopened.clone(),
                Arc::new(
                    jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                        &f.tmp.path().join("db"),
                    ),
                ),
                Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
            )),
            f.models.clone(),
            Arc::new(LocalAudioIdentity),
            f.ownership.clone(),
        );
        let done = resume.analyze(f.input()).await.unwrap();
        assert_eq!(done.id, plan.id);
        assert_eq!(
            done.sources[0].transcription.as_deref(),
            Some(detail.runs[0].id.as_str())
        );
        assert_eq!(f.engine.calls.lock().unwrap().len(), 4);
        let current = reopened.detail("r").await.unwrap().unwrap().segments;
        assert_eq!(current.len(), 2);
        assert_eq!(
            reopened
                .original_transcript("r")
                .await
                .unwrap()
                .unwrap()
                .segments
                .unwrap(),
            current
        );
        assert!(reopened.transcript_candidate("r").await.unwrap().is_none());
    }
}

#[tokio::test]
async fn analysis_recovers_accepted_sources_after_restore_and_refuses_discard_after_reopen() {
    use jesinia_application::transcripts::*;

    for decision in [CandidateDecision::Accept, CandidateDecision::Discard] {
        let f = Fixture::new(true, true).await;
        let crash = MeetingAnalysisService::new(
            f.store.clone(),
            Arc::new(LostAsrCheckpoint {
                store: f.store.clone(),
                completed_count: 2,
            }),
            f.processing.clone(),
            Arc::new(SpeakerService::new(
                f.store.clone(),
                f.store.clone(),
                f.store.clone(),
                f.engine.clone(),
                f.models.clone(),
                f.store.clone(),
                Arc::new(
                    jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                        &f.tmp.path().join("db"),
                    ),
                ),
                Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
            )),
            f.models.clone(),
            Arc::new(LocalAudioIdentity),
            f.ownership.clone(),
        );
        assert!(crash.analyze(f.input()).await.is_err());
        drop(crash);

        let decisions = TranscriptDecisionService::new(f.store.clone(), f.store.clone());
        let inspection = decisions.inspect("r").await.unwrap();
        let request = DecideCandidateInput {
            recording_id: "r".into(),
            candidate_id: inspection.preview.unwrap().candidate.id,
            expected_revision: inspection.selection.revision,
            decision,
        };
        let receipt = decisions.decide_candidate(request.clone()).await.unwrap();
        let pending = f.analysis.show("r").await.unwrap().unwrap();
        assert_eq!(receipt.analysis_id.as_deref(), Some(pending.id.as_str()));
        assert_eq!(receipt.run_ids.len(), 2);
        assert_eq!(
            pending
                .sources
                .iter()
                .filter(|source| source.transcription.is_none())
                .count(),
            1
        );
        if decision == CandidateDecision::Accept {
            assert!(
                decisions
                    .restore_original(RestoreOriginalInput {
                        recording_id: "r".into(),
                        expected_revision: receipt.resulting_revision,
                    })
                    .await
                    .unwrap()
                    .changed
            );
        }
        assert_eq!(decisions.decide_candidate(request).await.unwrap(), receipt);
        let reopened = Arc::new(SqliteStore::new(
            open_existing(&f.tmp.path().join("db")).await.unwrap(),
        ));
        let resume = MeetingAnalysisService::new(
            reopened.clone(),
            reopened.clone(),
            Arc::new(ProcessingService::new(
                reopened.clone(),
                reopened.clone(),
                f.models.clone(),
                f.engine.clone(),
                reopened.clone(),
                f.ownership.clone(),
                reopened.clone(),
            )),
            Arc::new(SpeakerService::new(
                reopened.clone(),
                reopened.clone(),
                reopened.clone(),
                f.engine.clone(),
                f.models.clone(),
                reopened.clone(),
                Arc::new(
                    jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                        &f.tmp.path().join("db"),
                    ),
                ),
                Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
            )),
            f.models.clone(),
            Arc::new(LocalAudioIdentity),
            f.ownership.clone(),
        );
        for _ in 0..2 {
            let result = resume.analyze(f.input()).await;
            if decision == CandidateDecision::Accept {
                let done = result.unwrap();
                assert_eq!(done.id, pending.id);
                assert_eq!(done.status, "completed");
                assert!(done.sources.iter().all(|source| {
                    source.diarization.is_some()
                        && receipt
                            .run_ids
                            .contains(source.transcription.as_ref().unwrap())
                }));
            } else {
                assert!(
                    matches!(result, Err(AnalyzeMeetingError::Processing(ProcessingError::Conflict(message))) if message.contains("explicitly discarded"))
                );
            }
        }
        {
            let calls = f.engine.calls.lock().unwrap();
            assert_eq!(calls.iter().filter(|(_, model)| model == "asr").count(), 2);
            assert_eq!(
                calls.iter().filter(|(_, model)| model == "diari").count(),
                if decision == CandidateDecision::Accept {
                    2
                } else {
                    0
                }
            );
        }
        let detail = reopened.detail("r").await.unwrap().unwrap();
        assert_eq!(detail.segments, f.bundle.segments);
        assert_eq!(detail.recording.title(), "My title");
        assert!(reopened.transcript_candidate("r").await.unwrap().is_none());
    }
}

#[tokio::test]
async fn notes_follow_effective_current_after_staging_decisions_attribution_and_restore() {
    use jesinia_application::{meeting_assistance::*, transcripts::*};
    use jesinia_domain::meeting_assistance::*;
    use serde_json::Value;

    #[derive(Default)]
    struct Provider(Mutex<Vec<Value>>);
    #[async_trait]
    impl MeetingTextGeneration for Provider {
        async fn check(&self, _: MeetingProvider) -> Result<Vec<String>, CapabilityError> {
            Ok(vec![])
        }
        async fn generate(
            &self,
            _: &MeetingRoute,
            _: &str,
            data: &Value,
            _: &Value,
        ) -> Result<Value, CapabilityError> {
            self.0.lock().unwrap().push(data.clone());
            Ok(json!({"summary":"Fixture notes","decisions":[],"action_items":[],"notes":[]}))
        }
    }

    let f = Fixture::new(false, false).await;
    f.import_without_transcript().await;
    let initial = f.analysis.analyze(f.input()).await.unwrap();
    let library = Arc::new(LibraryService::new(
        f.store.clone(),
        f.store.clone(),
        Arc::new(jesinia_infrastructure::artifacts::MacParakeetArtifacts),
    ));
    let provider = Arc::new(Provider::default());
    let assistance = MeetingAssistanceService::new(
        library.clone(),
        f.store.clone(),
        f.store.clone(),
        f.store.clone(),
        provider.clone(),
        Arc::new(
            jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                &f.tmp.path().join("db"),
            ),
        ),
    );
    let notes = || {
        assistance.generate_notes(GenerateMeetingNotesInput {
            recording_id: "r".into(),
            template_id: None,
        })
    };
    assert!(matches!(
        notes().await,
        Err(MeetingGenerationError::Disabled(_))
    ));
    assistance
        .save_preferences(MeetingAssistancePreferences {
            authorized: true,
            automatic_notes: true,
            automatic_titles: true,
            route: Some(MeetingRoute {
                provider: MeetingProvider::Codex,
                model: String::new(),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let original = library.show("r").await.unwrap().segments[0].clone();
    f.store
        .create_profile(&SpeakerProfile {
            id: "fixture-profile".into(),
            name: "Confirmed Fixture Speaker".into(),
            created_at: now(),
        })
        .await
        .unwrap();
    assert!(
        f.store
            .correct(
                &Correction {
                    id: "original-correction".into(),
                    segment_id: original.id.clone(),
                    profile_id: Some("fixture-profile".into()),
                    replacement_text: Some("Corrected original text".into()),
                    action: "assign".into(),
                    created_at: now(),
                    batch: None,
                },
                0,
                None
            )
            .await
            .unwrap()
    );
    let original_notes = notes().await.unwrap();
    assert!(!original_notes.stale);

    let decisions = TranscriptDecisionService::new(f.store.clone(), f.store.clone());
    let mut rerun = f.input();
    rerun.new_run = true;
    f.choose_meeting_model(Some("asr-meet"));
    let mut accepted_plan = None;
    for decision in [CandidateDecision::Discard, CandidateDecision::Accept] {
        let staged = f.analysis.analyze(rerun.clone()).await.unwrap();
        assert_ne!(
            staged.sources[0].transcription,
            initial.sources[0].transcription
        );
        assert!(!assistance.history("r").await.unwrap().revisions[0].stale);
        let inspection = decisions.inspect("r").await.unwrap();
        let request = DecideCandidateInput {
            recording_id: "r".into(),
            candidate_id: inspection.preview.unwrap().candidate.id,
            expected_revision: inspection.selection.revision,
            decision,
        };
        let receipt = decisions.decide_candidate(request.clone()).await.unwrap();
        assert_eq!(decisions.decide_candidate(request).await.unwrap(), receipt);
        let history = assistance.history("r").await.unwrap();
        assert_eq!(
            history.revisions[0].stale,
            decision == CandidateDecision::Accept
        );
        assert!(history.automatic.is_empty());
        assert_eq!(provider.0.lock().unwrap().len(), 1);
        if decision == CandidateDecision::Accept {
            accepted_plan = Some(staged);
        }
    }

    let accepted = library.show("r").await.unwrap();
    let accepted_plan = accepted_plan.unwrap();
    assert_eq!(
        Some(&accepted.segments[0].run_id),
        accepted_plan.sources[0].transcription.as_ref()
    );
    assert_eq!(
        accepted.attributions[0].state,
        "anonymous_model_attribution"
    );
    let new_notes = notes().await.unwrap();
    assert!(!new_notes.stale);
    assert!(
        f.store
            .correct(
                &Correction {
                    id: "accepted-speaker".into(),
                    segment_id: accepted.segments[0].id.clone(),
                    profile_id: None,
                    replacement_text: None,
                    action: "unknown".into(),
                    created_at: now(),
                    batch: None,
                },
                0,
                None
            )
            .await
            .unwrap()
    );
    assert!(
        assistance
            .history("r")
            .await
            .unwrap()
            .revisions
            .iter()
            .all(|revision| revision.stale)
    );
    let revision = decisions.inspect("r").await.unwrap().selection.revision;
    assert!(
        decisions
            .restore_original(RestoreOriginalInput {
                recording_id: "r".into(),
                expected_revision: revision,
            })
            .await
            .unwrap()
            .changed
    );
    assert_eq!(
        f.analysis.analyze(f.input()).await.unwrap().id,
        accepted_plan.id
    );
    let restored = library.show("r").await.unwrap();
    assert_eq!(restored.segments, [original]);
    assert_eq!(restored.recording.title(), "My title");
    assert_eq!(restored.corrections.len(), 2);
    assert_eq!(
        restored.corrections[0].profile_id.as_deref(),
        Some("fixture-profile")
    );
    let history = assistance.history("r").await.unwrap();
    assert!(history.automatic.is_empty());
    assert!(
        history
            .revisions
            .iter()
            .find(|r| r.saved.id == new_notes.saved.id)
            .unwrap()
            .stale
    );
    assert!(
        !history
            .revisions
            .iter()
            .find(|r| r.saved.id == original_notes.saved.id)
            .unwrap()
            .stale
    );
    let requests = provider.0.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0]["transcript"][0]["text"],
        "Corrected original text"
    );
    assert_eq!(
        requests[0]["transcript"][0]["speaker"],
        "Confirmed Fixture Speaker"
    );
    assert_eq!(requests[1]["transcript"][0]["text"], "Synthetic words");
    assert_eq!(
        requests[1]["transcript"][0]["speaker"],
        "Unidentified speaker 1"
    );
}

fn recognition() -> RecognitionConfig {
    RecognitionConfig {
        version: 1,
        embedding: AnalysisModel {
            id: "embed".into(),
            revision: "1".into(),
        },
        scoring: ReferenceScoring::Mean,
        policy: MatchPolicy {
            minimum_score: 0.8,
            minimum_margin: 0.1,
            minimum_examples: 2,
        },
        single_candidate_minimum_score: Some(0.9),
    }
}
fn recognition_input(microphone: bool) -> RecordMeetingInput {
    RecordMeetingInput {
        recognition: Some(recognition()),
        ..native_meeting_input(microphone, true)
    }
}
impl Fixture {
    /// Two separate verified clips of one synthetic person in one recording.
    async fn enroll_references(&self, recording: &str) {
        if self.store.detail(recording).await.unwrap().is_none() {
            let mut other = self.bundle.clone();
            other.recording.id = recording.into();
            other.recording.source_key = format!("fixture:{recording}");
            for track in &mut other.tracks {
                track.id = format!("{recording}-{}", track.id);
                track.recording_id = recording.into();
            }
            other.segments.clear();
            self.store.import(&other).await.unwrap();
        }
        if self.store.profiles().await.unwrap().is_empty() {
            self.store
                .create_profile(&SpeakerProfile {
                    id: "fixture-person".into(),
                    name: "Fixture person".into(),
                    created_at: now(),
                })
                .await
                .unwrap();
        }
        let detail = self.store.detail(recording).await.unwrap().unwrap();
        for n in 0..2 {
            self.store
                .enroll(&VoiceExample {
                    id: format!("{recording}-{n}"),
                    profile_id: "fixture-person".into(),
                    recording_id: recording.into(),
                    track_id: detail.tracks[0].id.clone(),
                    start_ms: n * 4000,
                    end_ms: n * 4000 + 4000,
                    model: "fixture-space".into(),
                    revision: "1".into(),
                    capture_domain: "system".into(),
                    vector: vec![1., 0.],
                    verified_at: now(),
                })
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn pinned_recognition_resumes_unchanged_and_counts_independent_recordings() {
    for (references, expected) in [(&["r2"][..], None), (&["r2", "r3"], Some("fixture-person"))] {
        let f = Fixture::new(false, false).await;
        for recording in references {
            f.enroll_references(recording).await;
        }
        *f.engine.fail.lock().unwrap() = Some("system:diari".into());
        let service = f.meeting();
        service
            .record(recognition_input(false), Arc::new(AtomicBool::new(true)))
            .await
            .unwrap_err();
        let plan = service.pending().await.unwrap().pop().unwrap();
        let recipe = plan.speaker_analysis.clone().unwrap();
        assert_eq!(recipe.recognition, Some(recognition()));
        assert_eq!(recipe.embedding, None);

        // Verified references from the recording under analysis never count.
        f.enroll_references("r").await;
        *f.models.embedding.lock().unwrap() = Some("other-embedding".into());
        f.choose_meeting_model(Some("asr-later"));
        *f.engine.fail.lock().unwrap() = None;
        let done = f
            .meeting()
            .finalize(FinalizeMeetingInput {
                id: "r".into(),
                model: None,
            })
            .await
            .unwrap();
        assert_eq!(done.speaker_analysis, Some(recipe));
        let analysis = f.analysis.show("r").await.unwrap().unwrap();
        assert_eq!(analysis.recognition, Some(recognition()));
        assert_eq!(analysis.embedding, Some(recognition().embedding));
        assert_eq!(analysis.matching_policy, Some(recognition().policy));
        assert_eq!(*f.engine.embedded_with.lock().unwrap(), ["embed"]);
        let suggestions = f.store.suggestions(Some("r")).await.unwrap();
        let decision = &suggestions[0].decision;
        assert_eq!(decision.suggested_profile.as_deref(), expected);
        assert_eq!(decision.reference_scoring, ReferenceScoring::Mean);
        assert_eq!(decision.candidates[0].examples, references.len());

        // A manual resume keeps the saved choice without repeating comparison.
        assert_eq!(
            f.analysis.analyze(f.input()).await.unwrap().recognition,
            Some(recognition())
        );
        assert_eq!(f.engine.embeddings.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn capture_recovery_keeps_pinned_recognition() {
    let f = Fixture::new(false, false).await;
    let pool = open_existing(&f.tmp.path().join("db")).await.unwrap();
    sqlx::query("CREATE TRIGGER reject_track BEFORE INSERT ON tracks BEGIN SELECT RAISE(ABORT, 'injected track import failure'); END")
        .execute(&pool).await.unwrap();
    let service = f.meeting_with_capture(f.native_capture());
    service
        .capture_and_save(recognition_input(false), Arc::new(AtomicBool::new(true)))
        .await
        .unwrap_err();
    let directory = std::fs::read_dir(f.tmp.path().join("captures"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let session: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.join("session.json")).unwrap()).unwrap();
    assert_eq!(
        session["final_transcription"]["speaker_analysis"]["recognition"],
        json!(recognition())
    );
    sqlx::query("DROP TRIGGER reject_track")
        .execute(&pool)
        .await
        .unwrap();
    *f.models.embedding.lock().unwrap() = Some("other-embedding".into());
    CaptureRecoveryService::new(
        Arc::new(NativeBridge::new("unused".into(), f.tmp.path().into())),
        f.store.clone(),
        f.store.clone(),
        f.store.clone(),
    )
    .recover_directory(&directory)
    .await
    .unwrap();
    let plan = service.pending().await.unwrap().pop().unwrap();
    assert_eq!(
        json!(plan.speaker_analysis),
        session["final_transcription"]["speaker_analysis"]
    );
    service
        .finalize(FinalizeMeetingInput {
            id: plan.recording_id.clone(),
            model: None,
        })
        .await
        .unwrap();
    assert_eq!(*f.engine.embedded_with.lock().unwrap(), ["embed"]);
    let analysis = f.analysis.show(&plan.recording_id).await.unwrap().unwrap();
    assert_eq!(analysis.recognition, Some(recognition()));
}

#[tokio::test]
async fn malformed_recognition_is_refused_before_capture_and_on_resume() {
    let f = Fixture::new(false, false).await;
    let service = f.meeting_with_capture(f.native_capture());
    type Change = fn(&mut RecognitionConfig);
    let changes: [Change; 12] = [
        |c| c.version = 2,
        |c| c.embedding.id = " ".into(),
        |c| c.embedding.revision = String::new(),
        |c| c.embedding.revision = "2".into(),
        |c| c.embedding.id = "diari".into(),
        |c| c.scoring = ReferenceScoring::StrongestIndependent,
        |c| c.policy.minimum_score = f64::NAN,
        |c| c.policy.minimum_score = 1.5,
        |c| c.policy.minimum_margin = -0.1,
        |c| c.policy.minimum_examples = 0,
        |c| c.single_candidate_minimum_score = Some(f64::NAN),
        // This model's existing minimum is two independent recordings.
        |c| {
            c.embedding.id = REDIMNET2_B2.into();
            c.scoring = ReferenceScoring::StrongestIndependent;
            c.policy.minimum_examples = 1;
        },
    ];
    for change in changes {
        let mut config = recognition();
        change(&mut config);
        let mut input = recognition_input(false);
        input.recognition = Some(config.clone());
        assert!(
            service
                .capture_and_save(input, Arc::new(AtomicBool::new(true)))
                .await
                .is_err(),
            "{config:?}"
        );
    }
    let mut input = recognition_input(false);
    input.analyze_speakers = false;
    assert_eq!(
        service
            .capture_and_save(input, Arc::new(AtomicBool::new(true)))
            .await
            .unwrap_err()
            .kind(),
        "invalid_input"
    );
    assert!(!f.tmp.path().join("captures").exists());
    assert!(f.store.list(None).await.unwrap().is_empty());

    for (field, value) in [("unexpected", json!(true)), ("scoring", json!("median"))] {
        let mut saved = json!(recognition());
        saved[field] = value;
        assert!(serde_json::from_value::<RecognitionConfig>(saved).is_err());
    }
    for floor in [f64::INFINITY, 1.1, -1.1, 0.7] {
        let mut config = recognition();
        config.single_candidate_minimum_score = Some(floor);
        assert!(config.validate().is_err(), "{floor}");
    }
    let mut absent = json!(recognition());
    absent
        .as_object_mut()
        .unwrap()
        .remove("single_candidate_minimum_score");
    let absent: RecognitionConfig = serde_json::from_value(absent).unwrap();
    assert_eq!(absent.single_candidate_minimum_score, None);
    assert!(
        json!(absent)
            .get("single_candidate_minimum_score")
            .is_none()
    );
    let mut incomplete = json!(recognition());
    incomplete.as_object_mut().unwrap().remove("policy");
    assert!(serde_json::from_value::<RecognitionConfig>(incomplete).is_err());

    service
        .capture_and_save(recognition_input(false), Arc::new(AtomicBool::new(true)))
        .await
        .unwrap();
    let plan = service.pending().await.unwrap().pop().unwrap();
    let mut invalid = plan.clone();
    invalid
        .speaker_analysis
        .as_mut()
        .unwrap()
        .recognition
        .as_mut()
        .unwrap()
        .version = 2;
    assert!(
        f.store
            .replace_finalization(&plan.recording_id, Some(&plan), &invalid)
            .await
            .is_err()
    );
    let pool = open_existing(&f.tmp.path().join("db")).await.unwrap();
    sqlx::query("UPDATE recordings SET metadata=json_set(metadata, '$.meeting_finalization.speaker_analysis.recognition.version', 2)")
        .execute(&pool)
        .await
        .unwrap();
    let error = service
        .finalize(FinalizeMeetingInput {
            id: plan.recording_id,
            model: None,
        })
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "invalid_input");
    assert!(f.engine.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn plans_without_recognition_keep_their_saved_shape_and_stay_off() {
    let model = |id: &str| json!({"id":id,"revision":"1"});
    let legacy = json!({"asr":model("asr"),"diarization":model("diari"),"embedding":null});
    let recipe: AnalysisRecipe = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(recipe.recognition, None);
    assert_eq!(json!(recipe), legacy);

    let f = Fixture::new(false, false).await;
    f.enroll_references("r2").await;
    let service = f.meeting();
    let input = RecordMeetingInput {
        recognition: None,
        ..native_meeting_input(false, true)
    };
    let done = service
        .record(input, Arc::new(AtomicBool::new(true)))
        .await
        .unwrap()
        .finalization
        .unwrap();
    assert!(
        !json!(done)["speaker_analysis"]
            .as_object()
            .unwrap()
            .contains_key("recognition")
    );
    let saved = json!(f.analysis.show("r").await.unwrap().unwrap());
    assert!(!saved.as_object().unwrap().contains_key("recognition"));
    let reread: MeetingAnalysis = serde_json::from_value(saved.clone()).unwrap();
    reread.validate().unwrap();
    assert_eq!(json!(reread), saved);
    assert_eq!(f.engine.embeddings.load(Ordering::SeqCst), 0);
    assert!(f.store.suggestions(Some("r")).await.unwrap().is_empty());
}

#[tokio::test]
async fn pinned_mean_uses_every_clip_but_one_unit_per_recording() {
    // Cosines against the synthetic query [1, 0]: 1, 0 and 0.6 in one meeting.
    for (second_meeting, score, recordings) in
        [(false, 1.6 / 3., 1), (true, (1.6 / 3. + 1.) / 2., 2)]
    {
        let f = Fixture::new(false, false).await;
        f.enroll_references("r2").await;
        for n in 0..2 {
            f.store.remove_example(&format!("r2-{n}")).await.unwrap();
        }
        let clip = |recording: &str, n: i64, vector: [f32; 2]| VoiceExample {
            id: format!("{recording}-clip-{n}"),
            profile_id: "fixture-person".into(),
            recording_id: recording.into(),
            track_id: format!("{recording}-system"),
            start_ms: n * 4000,
            end_ms: n * 4000 + 4000,
            model: "fixture-space".into(),
            revision: "1".into(),
            capture_domain: "system".into(),
            vector: vector.into(),
            verified_at: now(),
        };
        for (n, vector) in [[1., 0.], [0., 1.], [0.6, 0.8]].into_iter().enumerate() {
            f.store.enroll(&clip("r2", n as i64, vector)).await.unwrap();
        }
        if second_meeting {
            f.enroll_references("r3").await;
        }
        *f.engine.fail.lock().unwrap() = Some("system:diari".into());
        let service = f.meeting();
        service
            .record(recognition_input(false), Arc::new(AtomicBool::new(true)))
            .await
            .unwrap_err();
        // The analyzed recording's own references must not contribute.
        f.enroll_references("r").await;
        *f.engine.fail.lock().unwrap() = None;
        service
            .finalize(FinalizeMeetingInput {
                id: "r".into(),
                model: None,
            })
            .await
            .unwrap();
        let suggestions = f.store.suggestions(Some("r")).await.unwrap();
        let candidate = &suggestions[0].decision.candidates[0];
        assert!((candidate.score - score).abs() < 1e-6, "{candidate:?}");
        assert_eq!(candidate.examples, recordings);
        assert!(suggestions[0].decision.suggested_profile.is_none());
    }
}

#[tokio::test]
async fn lone_candidate_receipts_keep_the_pinned_floor_through_retry_on_both_models() {
    for model in ["embed", REDIMNET2_B2] {
        for floor in [None, Some(0.9)] {
            let f = Fixture::new(false, false).await;
            for recording in ["r2", "r3"] {
                f.enroll_references(recording).await;
            }
            let mut config = recognition();
            config.single_candidate_minimum_score = floor;
            if model == REDIMNET2_B2 {
                config.embedding.id = model.into();
                config.scoring = ReferenceScoring::StrongestIndependent;
                // Match the references to this model's vector space.
                let pool = open_existing(&f.tmp.path().join("db")).await.unwrap();
                sqlx::query("UPDATE voice_examples SET data=json_set(data, '$.model', ?1)")
                    .bind(model)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let mut input = recognition_input(false);
            input.recognition = Some(config.clone());
            f.meeting()
                .record(input, Arc::new(AtomicBool::new(true)))
                .await
                .unwrap();
            let receipt = f.store.suggestions(Some("r")).await.unwrap().remove(0);
            assert_eq!(receipt.recognition, Some(config.clone()));
            assert_eq!(
                (
                    receipt.decision.suggested_profile.as_deref(),
                    receipt.decision.reason.as_str()
                ),
                if floor.is_some() {
                    (Some("fixture-person"), "meets_single_candidate_floor")
                } else {
                    (None, "unknown_single_candidate_without_floor")
                }
            );

            // Retry after a crash between saving the receipt and its checkpoint.
            let done = f.analysis.show("r").await.unwrap().unwrap();
            let mut interrupted = done.clone();
            interrupted.status = "failed".into();
            interrupted.suggestions.clear();
            assert!(
                f.store
                    .replace_analysis(Some(&done), &interrupted)
                    .await
                    .unwrap()
            );
            let resumed = f.analysis.analyze(f.input()).await.unwrap();
            assert_eq!(resumed.suggestions, done.suggestions);
            assert_eq!(f.engine.embeddings.load(Ordering::SeqCst), 1);

            // A receipt made under another floor is never reused.
            let pool = open_existing(&f.tmp.path().join("db")).await.unwrap();
            sqlx::query("UPDATE speaker_suggestions SET data=json_set(data, '$.recognition.single_candidate_minimum_score', 1.0)")
                .execute(&pool)
                .await
                .unwrap();
            let mut interrupted = resumed.clone();
            interrupted.status = "failed".into();
            interrupted.suggestions.clear();
            assert!(
                f.store
                    .replace_analysis(Some(&resumed), &interrupted)
                    .await
                    .unwrap()
            );
            assert!(matches!(
                f.analysis.analyze(f.input()).await,
                Err(AnalyzeMeetingError::Incomplete(_))
            ));
        }
    }
}

fn voice(id: &str, recording: &str, domain: &str, vector: [f32; 2]) -> VoiceExample {
    VoiceExample {
        id: id.into(),
        profile_id: "fixture-person".into(),
        recording_id: recording.into(),
        track_id: format!("{recording}-system"),
        start_ms: 0,
        end_ms: 4000,
        model: "fixture-space".into(),
        revision: "1".into(),
        capture_domain: domain.into(),
        vector: vector.into(),
        verified_at: "2026-01-01T00:00:00Z".into(),
    }
}
/// A pinned after-Stop analysis with one candidate on each of two tracks and
/// one prior reference in each capture domain from each of two recordings.
async fn pinned_two_candidates() -> (Fixture, Vec<VoiceExample>) {
    let mut f = Fixture::new(true, false).await;
    f.bundle.segments.clear();
    for recording in ["r2", "r3"] {
        f.enroll_references(recording).await;
        for n in 0..2 {
            f.store
                .remove_example(&format!("{recording}-{n}"))
                .await
                .unwrap();
        }
    }
    let references = vec![
        voice("system-2", "r2", "system", [1., 0.]),
        voice("mic-2", "r2", "microphone", [1., 0.]),
        voice("system-3", "r3", "system", [1., 0.]),
        voice("mic-3", "r3", "microphone", [1., 0.]),
    ];
    for reference in &references {
        f.store.enroll(reference).await.unwrap();
    }
    (f, references)
}
async fn record_pinned(f: &Fixture) -> Result<RecordedMeeting, RecordMeetingError> {
    f.meeting()
        .record(recognition_input(false), Arc::new(AtomicBool::new(true)))
        .await
}
async fn resume(f: &Fixture) -> Result<MeetingFinalization, FinalizeMeetingError> {
    f.meeting()
        .finalize(FinalizeMeetingInput {
            id: "r".into(),
            model: None,
        })
        .await
}
async fn receipts(f: &Fixture) -> serde_json::Value {
    json!(f.store.suggestions(Some("r")).await.unwrap())
}
async fn saved_analysis(f: &Fixture) -> MeetingAnalysis {
    f.analysis.show("r").await.unwrap().unwrap()
}

#[tokio::test]
async fn interrupted_pinned_comparison_continues_only_on_the_same_references() {
    for (change, continues) in [
        ("none", true),
        ("reorder", true),
        ("irrelevant", true),
        ("insert", false),
        ("remove", false),
        ("replace", false),
    ] {
        for lost_checkpoint in [false, true] {
            let (f, references) = pinned_two_candidates().await;
            f.engine.fail_embedding.store(2, Ordering::SeqCst);
            record_pinned(&f).await.unwrap_err();
            let mut interrupted = saved_analysis(&f).await;
            let evidence = interrupted.reference_evidence.clone().unwrap();
            let first = receipts(&f).await;
            assert_eq!(first.as_array().unwrap().len(), 1);
            assert_eq!(first[0]["reference_fingerprint"], evidence.sha256);
            assert!(!json!(evidence).to_string().contains("vector"));
            if lost_checkpoint {
                let saved = interrupted.clone();
                interrupted.suggestions.clear();
                assert!(
                    f.store
                        .replace_analysis(Some(&saved), &interrupted)
                        .await
                        .unwrap()
                );
            }
            match change {
                "reorder" => {
                    for reference in &references {
                        f.store.remove_example(&reference.id).await.unwrap();
                    }
                    for reference in references.iter().rev() {
                        f.store.enroll(reference).await.unwrap();
                    }
                }
                "irrelevant" => {
                    // The analyzed recording, another space and too short a clip.
                    f.store
                        .enroll(&voice("current", "r", "system", [0., 1.]))
                        .await
                        .unwrap();
                    let mut other = voice("other", "r2", "system", [0., 1.]);
                    other.model = "another-space".into();
                    f.store.enroll(&other).await.unwrap();
                    let mut short = voice("short", "r2", "system", [0., 1.]);
                    short.end_ms = 2000;
                    f.store.enroll(&short).await.unwrap();
                }
                "insert" => f
                    .store
                    .enroll(&voice("added", "r2", "system", [0., 1.]))
                    .await
                    .unwrap(),
                "remove" => {
                    f.store.remove_example("mic-3").await.unwrap();
                }
                "replace" => {
                    f.store.remove_example("mic-3").await.unwrap();
                    f.store
                        .enroll(&voice("mic-3", "r3", "microphone", [0.6, 0.8]))
                        .await
                        .unwrap();
                }
                _ => {}
            }
            let examples = json!(f.store.examples(None).await.unwrap());
            f.engine.fail_embedding.store(0, Ordering::SeqCst);
            let result = resume(&f).await;
            let after = receipts(&f).await;
            let analysis = saved_analysis(&f).await;
            assert_eq!(analysis.reference_evidence, Some(evidence.clone()));
            assert_eq!(after[0], first[0], "{change}");
            assert_eq!(json!(f.store.examples(None).await.unwrap()), examples);
            if continues {
                result.unwrap();
                assert_eq!(after.as_array().unwrap().len(), 2, "{change}");
                assert_eq!(after[1]["reference_fingerprint"], evidence.sha256);
                assert_eq!(analysis.suggestions.len(), 2);
                assert_eq!(f.engine.embeddings.load(Ordering::SeqCst), 3);
            } else {
                assert!(result.is_err(), "{change}");
                assert_eq!(after, first);
                assert_eq!(analysis.status, "failed");
                assert!(analysis.failures[0].contains("Start a new analysis of recording r"));
                assert_eq!(f.engine.embeddings.load(Ordering::SeqCst), 2);
            }
        }
    }
}

#[tokio::test]
async fn one_run_scores_one_reference_set_and_completed_results_stay() {
    let (f, _) = pinned_two_candidates().await;
    let f = Arc::new(f);
    f.engine.stall_embedding.store(2, Ordering::SeqCst);
    let worker = tokio::spawn({
        let f = f.clone();
        async move { record_pinned(&f).await.map(|_| ()) }
    });
    f.engine.started.notified().await;
    f.store.remove_example("mic-3").await.unwrap();
    f.store
        .enroll(&voice("added", "r2", "microphone", [0., 1.]))
        .await
        .unwrap();
    f.engine.release.notify_one();
    worker.await.unwrap().unwrap();
    let done = saved_analysis(&f).await;
    let saved = receipts(&f).await;
    for receipt in saved.as_array().unwrap() {
        assert_eq!(
            receipt["reference_fingerprint"],
            done.reference_evidence.as_ref().unwrap().sha256
        );
        assert_eq!(receipt["decision"]["candidates"][0]["score"], 1.0);
        assert_eq!(receipt["decision"]["candidates"][0]["examples"], 2);
    }
    // Later changes neither reopen nor rewrite a completed analysis.
    assert_eq!(
        json!(f.analysis.analyze(f.input()).await.unwrap()),
        json!(done)
    );
    resume(&f).await.unwrap();
    assert_eq!(receipts(&f).await, saved);
}

#[tokio::test]
async fn a_new_analysis_after_changed_references_keeps_earlier_results() {
    let (f, _) = pinned_two_candidates().await;
    f.engine.fail_embedding.store(2, Ordering::SeqCst);
    record_pinned(&f).await.unwrap_err();
    let stale = saved_analysis(&f).await;
    let first = receipts(&f).await;
    f.store.remove_example("mic-3").await.unwrap();
    f.engine.fail_embedding.store(0, Ordering::SeqCst);
    resume(&f).await.unwrap_err();

    let mut input = f.input();
    input.new_run = true;
    input.matching_policy = Some(recognition().policy);
    let next = f.analysis.analyze(input).await.unwrap();
    assert_ne!(next.id, stale.id);
    assert_eq!(next.status, "completed");
    let all = receipts(&f).await;
    assert_eq!(all.as_array().unwrap().len(), 3);
    assert_eq!(all[0], first[0]);
    let detail = f.store.detail("r").await.unwrap().unwrap();
    assert_eq!(
        detail.recording.metadata["analysis_history"][0]["id"],
        stale.id
    );
    assert!(f.meeting().pending().await.unwrap().is_empty());
}

impl Fixture {
    async fn restart(&self, analysis: &str) -> Result<MeetingAnalysis, RestartRecognitionError> {
        self.meeting()
            .restart_recognition(RestartRecognitionInput {
                recording_id: "r".into(),
                expected_analysis_id: analysis.into(),
            })
            .await
    }
    /// Everything a refused restart must leave alone.
    async fn saved_state(&self) -> serde_json::Value {
        let detail = self.store.detail("r").await.unwrap().unwrap();
        json!([
            detail.recording.metadata,
            detail.runs,
            detail.segments,
            detail.corrections,
            receipts(self).await,
            self.store.examples(None).await.unwrap(),
        ])
    }
}
/// Stops after one receipt, loses its checkpoint and then removes a reference.
async fn stale_pinned_analysis() -> (Fixture, MeetingAnalysis) {
    let (f, _) = pinned_two_candidates().await;
    f.engine.fail_embedding.store(2, Ordering::SeqCst);
    record_pinned(&f).await.unwrap_err();
    let saved = saved_analysis(&f).await;
    let mut lost = saved.clone();
    lost.suggestions.clear();
    assert!(f.store.replace_analysis(Some(&saved), &lost).await.unwrap());
    f.store.remove_example("mic-3").await.unwrap();
    f.engine.fail_embedding.store(0, Ordering::SeqCst);
    resume(&f).await.unwrap_err();
    let stale = saved_analysis(&f).await;
    (f, stale)
}

#[tokio::test]
async fn explicit_restart_compares_current_references_with_the_saved_recipe() {
    let (f, stale) = stale_pinned_analysis().await;
    let segment = f.store.detail("r").await.unwrap().unwrap().segments[0]
        .id
        .clone();
    f.store
        .correct(
            &Correction {
                id: "correction".into(),
                segment_id: segment,
                profile_id: None,
                replacement_text: Some("Human words".into()),
                action: "text".into(),
                created_at: now(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    let before = f.store.detail("r").await.unwrap().unwrap();
    let first = receipts(&f).await;
    let inference = f.engine.calls.lock().unwrap().len();
    *f.models.embedding.lock().unwrap() = Some("other-embedding".into());
    f.choose_meeting_model(Some("asr-later"));

    let next = f.restart(&stale.id).await.unwrap();
    assert_ne!(next.id, stale.id);
    assert_eq!(next.status, "completed");
    assert_eq!(next.recognition, Some(recognition()));
    assert_eq!(next.matching_policy, Some(recognition().policy));
    assert_ne!(next.reference_evidence, stale.reference_evidence);
    // Valid transcription and speaker runs are reused.
    assert_eq!(f.engine.calls.lock().unwrap().len(), inference);
    for (new, old) in next.sources.iter().zip(&stale.sources) {
        assert_eq!(new.transcription, old.transcription);
        assert_eq!(new.diarization, old.diarization);
    }
    let all = receipts(&f).await;
    assert_eq!(all.as_array().unwrap().len(), 3);
    assert_eq!(all[0], first[0]);
    assert!(
        f.engine
            .embedded_with
            .lock()
            .unwrap()
            .iter()
            .all(|m| m == "embed")
    );
    let after = f.store.detail("r").await.unwrap().unwrap();
    assert_eq!(json!(after.runs), json!(before.runs));
    assert_eq!(json!(after.segments), json!(before.segments));
    assert_eq!(json!(after.corrections), json!(before.corrections));
    assert_eq!(
        after.recording.metadata["analysis_history"][0],
        json!(stale)
    );
    assert!(f.meeting().pending().await.unwrap().is_empty());

    // Finalizing again, and a repeated request, change nothing.
    let state = f.saved_state().await;
    resume(&f).await.unwrap();
    resume(&f).await.unwrap();
    for id in [&stale.id, &next.id] {
        assert!(matches!(
            f.restart(id).await,
            Err(RestartRecognitionError::Analysis(
                AnalyzeMeetingError::Conflict(_)
            ))
        ));
    }
    assert_eq!(f.saved_state().await, state);
    assert_eq!(f.engine.embeddings.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn restart_refusals_write_nothing() {
    let (f, stale) = stale_pinned_analysis().await;
    let state = f.saved_state().await;
    assert!(f.restart("another-analysis").await.is_err());
    assert!(matches!(
        f.meeting()
            .restart_recognition(RestartRecognitionInput {
                recording_id: "missing".into(),
                expected_analysis_id: stale.id.clone(),
            })
            .await,
        Err(RestartRecognitionError::NotFound(_))
    ));
    // A recording with references but no meeting plan.
    assert!(
        f.meeting()
            .restart_recognition(RestartRecognitionInput {
                recording_id: "r2".into(),
                expected_analysis_id: stale.id.clone(),
            })
            .await
            .is_err()
    );
    let plan: MeetingFinalization = serde_json::from_value(
        f.store
            .detail("r")
            .await
            .unwrap()
            .unwrap()
            .recording
            .metadata["meeting_finalization"]
            .clone(),
    )
    .unwrap();
    let lease = f.ownership.try_acquire(&plan.id).await.unwrap().unwrap();
    assert!(matches!(
        f.restart(&stale.id).await,
        Err(RestartRecognitionError::Conflict(_))
    ));
    drop(lease);
    *f.models.revision.lock().unwrap() = "2".into();
    assert!(f.restart(&stale.id).await.is_err());
    *f.models.revision.lock().unwrap() = "1".into();
    let path = f.tmp.path().join("mic");
    let original = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"replaced").unwrap();
    assert!(f.restart(&stale.id).await.is_err());
    assert_eq!(f.saved_state().await, state);
    assert_eq!(f.engine.embeddings.load(Ordering::SeqCst), 2);
    std::fs::write(&path, original).unwrap();
}

#[tokio::test]
async fn a_failed_restart_can_be_resumed_or_restarted_again() {
    for restart_again in [false, true] {
        let (f, stale) = stale_pinned_analysis().await;
        f.engine.fail_embedding.store(4, Ordering::SeqCst);
        assert!(f.restart(&stale.id).await.is_err());
        let failed = saved_analysis(&f).await;
        assert_ne!(failed.id, stale.id);
        assert_eq!(failed.status, "failed");
        assert_eq!(f.meeting().pending().await.unwrap().len(), 1);
        assert!(f.restart(&stale.id).await.is_err());
        assert_eq!(json!(saved_analysis(&f).await), json!(failed));
        let saved = receipts(&f).await;

        f.engine.fail_embedding.store(0, Ordering::SeqCst);
        if restart_again {
            assert_ne!(f.restart(&failed.id).await.unwrap().id, failed.id);
        } else {
            resume(&f).await.unwrap();
            assert_eq!(saved_analysis(&f).await.id, failed.id);
        }
        let all = receipts(&f).await;
        // One receipt from each attempt, plus the retry's own.
        assert_eq!(saved.as_array().unwrap().len(), 2);
        let expected = if restart_again { 4 } else { 3 };
        assert_eq!(all.as_array().unwrap().len(), expected);
        assert_eq!(all[0], saved[0]);
        assert_eq!(all[1], saved[1]);
        assert!(f.meeting().pending().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn restart_reuses_finished_speaker_runs_even_without_their_checkpoint() {
    for lost_checkpoint in [false, true] {
        let (f, _) = pinned_two_candidates().await;
        *f.engine.fail.lock().unwrap() = Some("system:diari".into());
        record_pinned(&f).await.unwrap_err();
        let mut failed = saved_analysis(&f).await;
        let finished = failed.sources[0].diarization.clone().unwrap();
        if lost_checkpoint {
            let saved = failed.clone();
            failed.sources[0].diarization = None;
            assert!(
                f.store
                    .replace_analysis(Some(&saved), &failed)
                    .await
                    .unwrap()
            );
        }
        *f.engine.fail.lock().unwrap() = None;
        let inference = f.engine.calls.lock().unwrap().len();
        let next = f.restart(&failed.id).await.unwrap();
        assert_eq!(next.sources[0].diarization, Some(finished));
        assert_eq!(
            f.engine.calls.lock().unwrap()[inference..],
            [("system".to_string(), "diari".to_string())]
        );
        assert!(f.meeting().pending().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn restart_refuses_a_meeting_that_did_not_opt_in() {
    let f = Fixture::new(false, false).await;
    *f.engine.fail.lock().unwrap() = Some("system:diari".into());
    let input = RecordMeetingInput {
        recognition: None,
        ..native_meeting_input(false, true)
    };
    f.meeting()
        .record(input, Arc::new(AtomicBool::new(true)))
        .await
        .unwrap_err();
    let failed = saved_analysis(&f).await;
    let state = f.saved_state().await;
    *f.engine.fail.lock().unwrap() = None;
    assert!(matches!(
        f.restart(&failed.id).await,
        Err(RestartRecognitionError::Conflict(_))
    ));
    assert_eq!(f.saved_state().await, state);
}

#[tokio::test]
async fn restart_preserves_an_unfinished_job_and_its_analysis() {
    use jesinia_application::processing::RunWrites;
    let (f, stale) = stale_pinned_analysis().await;
    let mut job = f
        .store
        .detail("r")
        .await
        .unwrap()
        .unwrap()
        .runs
        .into_iter()
        .find(|run| run.configuration["meeting_analysis_id"] == stale.id)
        .unwrap();
    job.id = jesinia_application::new_id();
    job.status = "running".into();
    job.completed_at = None;
    job.result = json!({});
    f.store.start(&job).await.unwrap();
    let before = f.saved_state().await;
    let error = f.restart(&stale.id).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("a job of this analysis is unfinished"),
        "{error}"
    );
    assert_eq!(f.saved_state().await, before);
}

fn recognition_settings(f: &Fixture) -> MeetingRecognitionSettingsService {
    MeetingRecognitionSettingsService::new(f.store.clone(), f.store.clone(), f.models.clone())
}
async fn enable_shown(
    settings: &MeetingRecognitionSettingsService,
) -> Result<AudioPreferences, EnableMeetingRecognitionError> {
    let input = chosen(settings).await;
    settings.enable(input).await
}
/// The explicit values, confirmed against what is shown right now.
async fn chosen(settings: &MeetingRecognitionSettingsService) -> EnableMeetingRecognitionInput {
    let shown = settings.status().await.unwrap();
    EnableMeetingRecognitionInput {
        shown_revision: shown.preferences.revision,
        shown_model: shown.selected.model,
        policy: recognition().policy,
        single_candidate_minimum_score: Some(0.9),
    }
}
async fn analyzing_preferences(f: &Fixture) -> AudioPreferences {
    let preferences = AudioPreferences {
        microphone_uid: Some("fixture-mic".into()),
        meeting_audio_sources: MeetingAudioSources::System,
        transcribe_meetings_after_stop: true,
        analyze_meetings_after_stop: true,
        ..Default::default()
    };
    f.store
        .save_audio_preferences(&preferences)
        .await
        .unwrap()
        .expect("preferences were saved")
}

#[tokio::test]
async fn recognition_opt_in_round_trips_and_pins_the_selected_model() {
    let f = Fixture::new(false, false).await;
    let before = analyzing_preferences(&f).await;
    let settings = recognition_settings(&f);
    let saved = settings.enable(chosen(&settings).await).await.unwrap();
    assert_eq!(saved.meeting_recognition, Some(recognition()));
    let restored = f.store.audio_preferences().await.unwrap();
    assert_eq!(json!(restored), json!(saved));
    assert_eq!(restored.microphone_uid, before.microphone_uid);

    // A meeting planned from the preference keeps it after it is turned off.
    let restored_revision = restored.revision;
    *f.engine.fail.lock().unwrap() = Some("system:diari".into());
    let mut input = native_meeting_input(false, true);
    input.recognition = restored.meeting_recognition;
    f.meeting()
        .record(input, Arc::new(AtomicBool::new(true)))
        .await
        .unwrap_err();
    let off = settings.disable().await.unwrap();
    assert_eq!(off.meeting_recognition, None);
    assert!(off.analyze_meetings_after_stop);
    assert_eq!(off.revision, restored_revision + 1);
    // Its values are kept for a later opt-in, and nothing else changed.
    assert_eq!(off.last_recognition, [recognition()]);
    assert_eq!(off.custom_recognition, [recognition()]);
    assert_eq!(
        json!(f.store.audio_preferences().await.unwrap()),
        json!(off)
    );
    assert_eq!(
        json!(AudioPreferences {
            revision: before.revision,
            last_recognition: vec![],
            custom_recognition: vec![],
            ..off.clone()
        }),
        json!(before)
    );
    *f.engine.fail.lock().unwrap() = None;
    let plan = resume(&f).await.unwrap().speaker_analysis.unwrap();
    assert_eq!(plan.recognition, Some(recognition()));
}

#[tokio::test]
async fn refused_recognition_setup_saves_nothing() {
    let f = Fixture::new(false, false).await;
    let settings = recognition_settings(&f);
    // Speaker analysis is off in a fresh library.
    assert_eq!(
        settings
            .enable(chosen(&settings).await)
            .await
            .unwrap_err()
            .kind(),
        "conflict"
    );
    let before = json!(analyzing_preferences(&f).await);
    type Change = fn(&mut EnableMeetingRecognitionInput);
    let changes: [Change; 6] = [
        |i| i.policy.minimum_score = f64::NAN,
        |i| i.policy.minimum_score = 1.1,
        |i| i.policy.minimum_margin = -0.1,
        |i| i.policy.minimum_examples = 0,
        |i| i.single_candidate_minimum_score = Some(0.7),
        |i| i.single_candidate_minimum_score = Some(f64::INFINITY),
    ];
    for change in changes {
        let mut input = chosen(&settings).await;
        change(&mut input);
        assert_eq!(
            settings.enable(input).await.unwrap_err().kind(),
            "invalid_input"
        );
    }
    f.models.missing.store(true, Ordering::SeqCst);
    assert_eq!(
        settings
            .enable(chosen(&settings).await)
            .await
            .unwrap_err()
            .kind(),
        "conflict"
    );
    f.models.missing.store(false, Ordering::SeqCst);
    *f.models.embedding.lock().unwrap() = Some("diari".into());
    assert_eq!(
        settings
            .enable(chosen(&settings).await)
            .await
            .unwrap_err()
            .kind(),
        "conflict"
    );
    // The stronger model needs two recordings.
    *f.models.embedding.lock().unwrap() = Some(REDIMNET2_B2.into());
    let mut one = chosen(&settings).await;
    one.policy.minimum_examples = 1;
    assert_eq!(
        settings.enable(one).await.unwrap_err().kind(),
        "invalid_input"
    );
    assert_eq!(json!(f.store.audio_preferences().await.unwrap()), before);
    let stronger = settings.enable(chosen(&settings).await).await.unwrap();
    assert_eq!(
        stronger.meeting_recognition.unwrap().scoring,
        ReferenceScoring::StrongestIndependent
    );
}

#[tokio::test]
async fn recognition_enables_only_the_model_and_preferences_that_were_shown() {
    let f = Fixture::new(false, false).await;
    analyzing_preferences(&f).await;
    let settings = recognition_settings(&f);
    let status = settings.status().await.unwrap();
    assert!(status.selected.ready);
    assert_eq!(status.saved_ready, None);

    // Another model was selected, or its revision moved, since it was shown.
    let changes: [fn(&Models); 2] = [
        |m| *m.embedding.lock().unwrap() = Some(REDIMNET2_B2.into()),
        |m| *m.revision.lock().unwrap() = "r2".into(),
    ];
    for change in changes {
        let input = chosen(&settings).await;
        let original = f.models.revision.lock().unwrap().clone();
        change(&f.models);
        let before = f.store.audio_preferences().await.unwrap();
        assert_eq!(settings.enable(input).await.unwrap_err().kind(), "conflict");
        assert_eq!(f.store.audio_preferences().await.unwrap(), before);
        *f.models.embedding.lock().unwrap() = None;
        *f.models.revision.lock().unwrap() = original;
    }
    // Preferences saved since they were shown.
    let input = chosen(&settings).await;
    let audio = AudioSettingsService::new(f.store.clone(), f.store.clone());
    audio.save(&audio.get().await.unwrap()).await.unwrap();
    assert_eq!(settings.enable(input).await.unwrap_err().kind(), "conflict");

    enable_shown(&settings).await.unwrap();
    // Saved readiness follows the pinned model, not the selected one.
    *f.models.embedding.lock().unwrap() = Some(REDIMNET2_B2.into());
    assert_eq!(settings.status().await.unwrap().saved_ready, Some(true));
    *f.models.revision.lock().unwrap() = "r2".into();
    assert_eq!(settings.status().await.unwrap().saved_ready, Some(false));
    f.models.missing.store(true, Ordering::SeqCst);
    let status = settings.status().await.unwrap();
    assert_eq!(status.saved_ready, Some(false));
    assert!(!status.selected.ready);
    // Turning it off needs no model.
    assert_eq!(settings.disable().await.unwrap().meeting_recognition, None);
}

#[tokio::test]
async fn recognition_never_returns_after_speaker_analysis_is_turned_off() {
    let f = Fixture::new(false, false).await;
    let earlier: AudioPreferences = serde_json::from_value(json!({
        "microphone_uid": null,
        "system_audio": true,
        "transcribe_meetings_after_stop": true,
        "analyze_meetings_after_stop": true
    }))
    .unwrap();
    assert_eq!(earlier.meeting_recognition, None);
    assert!(json!(earlier).get("meeting_recognition").is_none());

    analyzing_preferences(&f).await;
    let enabled = enable_shown(&recognition_settings(&f)).await.unwrap();
    let audio = AudioSettingsService::new(f.store.clone(), f.store.clone());
    // Turning analysis off without discarding the setup is refused.
    let mut inconsistent = enabled.clone();
    inconsistent.analyze_meetings_after_stop = false;
    assert!(audio.save(&inconsistent).await.is_err());
    for (transcribe, analyze) in [(true, false), (false, false)] {
        let mut next = audio.get().await.unwrap();
        next.meeting_recognition = enabled.meeting_recognition.clone();
        next.analyze_meetings_after_stop = true;
        next.transcribe_meetings_after_stop = true;
        let mut next = audio.save(&next).await.unwrap();
        next.set_after_stop(transcribe, analyze);
        let mut next = audio.save(&next).await.unwrap();
        next.set_after_stop(true, true);
        audio.save(&next).await.unwrap();
        assert_eq!(audio.get().await.unwrap().meeting_recognition, None);
    }
}

#[tokio::test]
async fn stale_microphone_edit_cannot_restore_disabled_recognition() {
    let f = Fixture::new(false, false).await;
    analyzing_preferences(&f).await;
    let settings = recognition_settings(&f);
    let mut stale = settings.enable(chosen(&settings).await).await.unwrap();
    settings.disable().await.unwrap();
    stale.microphone_uid = Some("another-fixture-mic".into());
    let audio = AudioSettingsService::new(f.store.clone(), f.store.clone());
    // Either refuse the stale form or preserve the current opt-out.
    let _ = audio.save(&stale).await;
    assert!(audio.get().await.unwrap().meeting_recognition.is_none());
}

#[tokio::test]
async fn competing_saves_keep_the_first_and_return_the_saved_state() {
    let f = Fixture::new(false, false).await;
    // Preferences written before revisions existed.
    let pool = open_existing(&f.tmp.path().join("db")).await.unwrap();
    sqlx::query("INSERT INTO audio_preferences(id,data) VALUES(1,?1)")
        .bind(
            json!({"microphone_uid":"old","system_audio":true,
                "transcribe_meetings_after_stop":true,"analyze_meetings_after_stop":true})
            .to_string(),
        )
        .execute(&pool)
        .await
        .unwrap();
    let audio = AudioSettingsService::new(f.store.clone(), f.store.clone());
    let baseline = audio.get().await.unwrap();
    assert_eq!(baseline.revision, 0);
    let forms: Vec<_> = (0..6)
        .map(|n| AudioPreferences {
            microphone_uid: Some(format!("mic-{n}")),
            ..baseline.clone()
        })
        .collect();
    let results = tokio::join!(
        audio.save(&forms[0]),
        audio.save(&forms[1]),
        audio.save(&forms[2]),
        audio.save(&forms[3]),
        audio.save(&forms[4]),
        audio.save(&forms[5]),
    );
    let results = [
        results.0, results.1, results.2, results.3, results.4, results.5,
    ];
    let saved: Vec<_> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].revision, 1);
    assert_eq!(audio.get().await.unwrap(), *saved[0]);
    for result in &results {
        if let Err(error) = result {
            assert_eq!(error.kind(), "conflict");
            assert!(error.to_string().contains("Reload"));
        }
    }

    // A form from before analysis was turned off cannot turn it back on.
    let stale = saved[0].clone();
    let mut off = stale.clone();
    off.set_after_stop(false, false);
    let off = audio.save(&off).await.unwrap();
    assert!(audio.save(&stale).await.is_err());
    assert_eq!(audio.get().await.unwrap(), off);
}

#[tokio::test]
async fn changes_during_the_model_check_are_never_overwritten() {
    for disable_meanwhile in [false, true] {
        let f = Arc::new(Fixture::new(false, false).await);
        analyzing_preferences(&f).await;
        if disable_meanwhile {
            enable_shown(&recognition_settings(&f)).await.unwrap();
        }
        let input = chosen(&recognition_settings(&f)).await;
        f.models.stall.store(true, Ordering::SeqCst);
        let enabling = tokio::spawn({
            let f = f.clone();
            async move { recognition_settings(&f).enable(input).await }
        });
        f.models.started.notified().await;
        let latest = if disable_meanwhile {
            recognition_settings(&f).disable().await.unwrap()
        } else {
            let audio = AudioSettingsService::new(f.store.clone(), f.store.clone());
            let mut next = audio.get().await.unwrap();
            next.microphone_uid = Some("chosen-meanwhile".into());
            audio.save(&next).await.unwrap()
        };
        f.models.release.notify_one();
        assert_eq!(enabling.await.unwrap().unwrap_err().kind(), "conflict");
        assert_eq!(f.store.audio_preferences().await.unwrap(), latest);
        assert_eq!(latest.meeting_recognition, None);
    }
}

#[tokio::test]
async fn disabling_applies_to_the_latest_preferences() {
    let f = Fixture::new(false, false).await;
    analyzing_preferences(&f).await;
    let settings = recognition_settings(&f);
    let audio = AudioSettingsService::new(f.store.clone(), f.store.clone());
    let mut edit = settings.enable(chosen(&settings).await).await.unwrap();
    edit.microphone_uid = Some("another".into());
    let (saved, disabled) = tokio::join!(audio.save(&edit), settings.disable());
    disabled.unwrap();
    let latest = audio.get().await.unwrap();
    assert_eq!(latest.meeting_recognition, None);
    // The competing edit either landed first and was kept, or was refused.
    assert_eq!(
        latest.microphone_uid.as_deref(),
        Some(if saved.is_ok() {
            "another"
        } else {
            "fixture-mic"
        })
    );
}

/// Synthetic voices: each clip's vector is chosen by where it starts.
#[derive(Default)]
struct Voices {
    vectors: Mutex<std::collections::BTreeMap<(String, i64), [f32; 3]>>,
    calls: AtomicUsize,
    /// Model and revision to report instead, for the clip starting there.
    mislabeled: Mutex<std::collections::BTreeMap<i64, (String, String)>>,
    stall: AtomicBool,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
    fail_next: AtomicBool,
}
#[async_trait]
impl VoiceEmbeddings for Voices {
    async fn embed(&self, request: &EmbeddingRequest) -> Result<EmbeddingOutput, CapabilityError> {
        assert!(request.yields_to_dictation);
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.stall.swap(false, Ordering::SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
        }
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(CapabilityError::message("synthetic embedding failure"));
        }
        let vector = self
            .vectors
            .lock()
            .unwrap()
            .get(&(request.track.id.clone(), request.start_ms))
            .copied()
            .ok_or_else(|| CapabilityError::message("no synthetic voice for this clip"))?;
        let (model, revision) = self
            .mislabeled
            .lock()
            .unwrap()
            .get(&request.start_ms)
            .cloned()
            .unwrap_or_else(|| ("wespeaker-voxceleb-resnet34".into(), VOICE_REVISION.into()));
        Ok(EmbeddingOutput {
            model,
            revision,
            vector: vector.into(),
            metrics: json!({}),
        })
    }
}
/// What the CPU build reports for the fixture's catalog revision "1".
const VOICE_REVISION: &str = "1:speakrs-0.7.0:masked-window-v1:cpu";
/// The named person, another voice and a near match of the named person.
const PERSON: [f32; 3] = [1., 0., 0.];
const STRANGER: [f32; 3] = [0.1, 0., 0.99];
// Keep the positive workflow fixture above the review floor. Normalizing
// [0.8, 0.6] from f32 yields a cosine just below 0.8.
const NEAR_PERSON: [f32; 3] = [0.81, 0.59, 0.];

/// A meeting with timed turns, given as (id, track, source start, source end).
async fn rematch_fixture(two: bool, turns: &[(&str, &str, i64, i64)]) -> Fixture {
    rematch_fixture_lasting(two, turns, 40_000).await
}
async fn rematch_fixture_lasting(
    two: bool,
    turns: &[(&str, &str, i64, i64)],
    duration_ms: i64,
) -> Fixture {
    let mut f = Fixture::new(two, false).await;
    *f.models.embedding.lock().unwrap() = Some("speakrs-community-1-cpu".into());
    for track in &mut f.bundle.tracks {
        track.duration_ms = Some(duration_ms);
    }
    f.bundle.recording.duration_ms = Some(duration_ms + 1250);
    f.bundle.segments = turns
        .iter()
        .enumerate()
        .map(|(ordinal, (id, track, start, end))| {
            let offset = if *track == "mic" { 1250 } else { 0 };
            TranscriptSegment {
                id: (*id).into(),
                recording_id: "r".into(),
                run_id: "import:r".into(),
                track_id: Some((*track).into()),
                ordinal,
                start_ms: Some(start + offset),
                end_ms: Some(end + offset),
                text: format!("Synthetic words {id}"),
                speaker_claim: None,
                evidence: json!({"local_start_ms":start,"local_end_ms":end}),
            }
        })
        .collect();
    f.store.import(&f.bundle).await.unwrap();
    f.store
        .create_profile(&SpeakerProfile {
            id: "fixture-person".into(),
            name: "Synthetic identity".into(),
            created_at: now(),
        })
        .await
        .unwrap();
    f
}
/// Saves a full-source speaker detection, given in source times.
async fn detected(f: &Fixture, track: &str, voices: &[(i64, i64, &str)]) {
    detected_as(f, &format!("speakers-{track}"), track, voices).await;
}
async fn detected_as(f: &Fixture, id: &str, track: &str, voices: &[(i64, i64, &str)]) {
    let offset = if track == "mic" { 1250 } else { 0 };
    let mut run = ProcessingRun {
        id: id.into(),
        recording_id: "r".into(),
        kind: "diarization".into(),
        model: "diari".into(),
        model_revision: "1".into(),
        status: "running".into(),
        started_at: now(),
        completed_at: None,
        configuration: json!({"track":{"id":track},"request":{}}),
        result: json!({}),
        error: None,
    };
    f.store.start(&run).await.unwrap();
    run.status = "completed".into();
    let intervals: Vec<_> = voices
        .iter()
        .map(|(start, end, speaker)| SpeakerInterval {
            start_ms: start + offset,
            end_ms: end + offset,
            speaker: (*speaker).into(),
            track_id: Some(track.into()),
        })
        .collect();
    run.result = json!({ "intervals": intervals });
    f.store.finish(&run, &[]).await.unwrap();
}
async fn verified(f: &Fixture, id: &str, recording: &str, track: &str, domain: &str) {
    f.store
        .enroll(&VoiceExample {
            id: id.into(),
            profile_id: "fixture-person".into(),
            recording_id: recording.into(),
            track_id: track.into(),
            start_ms: 0,
            end_ms: 4000,
            model: "wespeaker-voxceleb-resnet34".into(),
            revision: VOICE_REVISION.into(),
            capture_domain: domain.into(),
            vector: PERSON.into(),
            verified_at: now(),
        })
        .await
        .unwrap();
}
fn rematch_service(f: &Fixture, voices: Arc<Voices>) -> RematchService {
    let db = f.tmp.path().join("db");
    RematchService::new(RematchDependencies {
        library: f.store.clone(),
        speakers: f.store.clone(),
        embeddings: voices,
        models: f.models.clone(),
        ownership: Arc::new(
            jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(&db),
        ),
        work: f.store.clone(),
        files: Arc::new(LocalAudioIdentity),
        history: f.store.clone(),
    })
}
fn rematch_speakers(f: &Fixture) -> SpeakerService {
    let db = f.tmp.path().join("db");
    SpeakerService::new(
        f.store.clone(),
        f.store.clone(),
        f.store.clone(),
        f.engine.clone(),
        f.models.clone(),
        f.store.clone(),
        Arc::new(jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(&db)),
        Arc::new(LocalAudioIdentity),
    )
}
fn rematch_input(cancel: &Arc<AtomicBool>) -> RematchInput {
    RematchInput {
        recording_id: "r".into(),
        cancel: cancel.clone(),
    }
}
fn rematch_outcome<'a>(report: &'a RematchReport, segment: &str) -> &'a RematchOutcome {
    &report
        .rows
        .iter()
        .find(|row| row.segment_id == segment)
        .unwrap()
        .outcome
}
fn skipped(report: &RematchReport, segment: &str) -> RematchSkip {
    match rematch_outcome(report, segment) {
        RematchOutcome::Skipped(reason) => *reason,
        other => panic!("{segment} was compared: {other:?}"),
    }
}
fn compared<'a>(
    report: &'a RematchReport,
    segment: &str,
) -> (&'a RematchEvidence, &'a ReviewComparison) {
    match rematch_outcome(report, segment) {
        RematchOutcome::Compared {
            evidence,
            comparison,
        } => (evidence, comparison),
        other => panic!("{segment} was not compared: {other:?}"),
    }
}
/// Everything a pass must leave as it found it.
async fn retained(f: &Fixture) -> serde_json::Value {
    json!({
        "detail": f.store.detail("r").await.unwrap().unwrap(),
        "examples": f.store.examples(None).await.unwrap(),
        "suggestions": f.store.suggestions(None).await.unwrap(),
    })
}

#[tokio::test]
async fn rematch_names_a_first_meeting_and_leaves_a_voice_heard_mid_call_unknown() {
    let f = rematch_fixture(
        false,
        &[
            ("taught", "system", 0, 4000),
            ("again", "system", 5000, 9000),
            ("stranger", "system", 10_000, 14_000),
            ("short", "system", 15_000, 16_000),
            ("mixed", "system", 17_000, 23_000),
            ("unknown", "system", 24_000, 28_000),
            ("rejected", "system", 29_000, 33_000),
        ],
    )
    .await;
    detected(
        &f,
        "system",
        &[
            (0, 9000, "anonymous-0"),
            (10_000, 14_000, "anonymous-1"),
            (15_000, 20_000, "anonymous-0"),
            (20_000, 23_000, "anonymous-1"),
            (24_000, 33_000, "anonymous-0"),
        ],
    )
    .await;
    verified(&f, "first", "r", "system", "system").await;
    let speakers = rematch_speakers(&f);
    speakers
        .correct(CorrectSegmentInput {
            segment_id: "unknown".into(),
            profile_id: None,
            text: None,
            action: "unknown".into(),
        })
        .await
        .unwrap();
    let suggestion = speakers
        .suggest(SuggestSpeakerInput {
            recording_id: "r".into(),
            track_id: "system".into(),
            start_ms: 29_000,
            end_ms: 33_000,
            policy: MatchPolicy {
                minimum_score: 0.8,
                minimum_margin: 0.1,
                minimum_examples: 2,
            },
        })
        .await
        .unwrap();
    let review = speakers.review_suggestion(&suggestion.id).await.unwrap();
    speakers
        .resolve_suggestion(ResolveSuggestionInput {
            id: suggestion.id,
            review_revision: review.review_revision,
            action: "reject".into(),
            segment_id: None,
            profile_id: None,
        })
        .await
        .unwrap();
    let voices = Arc::new(Voices::default());
    voices.vectors.lock().unwrap().extend([
        (("system".to_string(), 5000), NEAR_PERSON),
        (("system".to_string(), 10_000), STRANGER),
    ]);
    let before = retained(&f).await;
    let report = rematch_service(&f, voices.clone())
        .rematch(rematch_input(&Default::default()))
        .await
        .unwrap();
    assert_eq!(
        compared(&report, "again")
            .1
            .decision
            .suggested_profile
            .as_deref(),
        Some("fixture-person")
    );
    let stranger = compared(&report, "stranger").1;
    assert_eq!(stranger.decision.suggested_profile, None);
    assert_eq!(stranger.unresolved, Some(ReviewUnresolved::BelowScore));
    assert_eq!(skipped(&report, "taught"), RematchSkip::AlreadyVerified);
    assert_eq!(skipped(&report, "short"), RematchSkip::OutsideClipLength);
    assert_eq!(skipped(&report, "mixed"), RematchSkip::SeveralVoices);
    assert_eq!(skipped(&report, "unknown"), RematchSkip::HumanDecision);
    assert_eq!(
        skipped(&report, "rejected"),
        RematchSkip::RejectedSuggestion
    );
    assert_eq!(
        report.counts,
        RematchCounts {
            suggested: 1,
            unresolved: 1,
            skipped: 5,
        }
    );
    assert_eq!(voices.calls.load(Ordering::SeqCst), 2);
    assert_eq!(retained(&f).await, before);
    assert!(f.engine.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn rematch_reads_two_sources_by_source_time_and_meeting_overlap() {
    let f = rematch_fixture(
        true,
        &[
            ("remote", "system", 5000, 9000),
            ("local", "mic", 10_000, 14_000),
            ("both-remote", "system", 20_000, 24_000),
            ("both-local", "mic", 19_000, 23_000),
            ("heard", "system", 31_000, 35_000),
        ],
    )
    .await;
    let remote = [(5000, 9000), (20_000, 24_000), (31_000, 35_000)];
    detected(
        &f,
        "system",
        &remote.map(|(start, end)| (start, end, "anonymous-0")),
    )
    .await;
    // The last voice shares time with "heard" only once the offset is applied.
    detected(
        &f,
        "mic",
        &[
            (10_000, 23_000, "anonymous-0"),
            (29_800, 30_200, "anonymous-0"),
        ],
    )
    .await;
    verified(&f, "remote-voice", "r0", "r0-system", "system").await;
    verified(&f, "local-voice", "r0", "r0-mic", "microphone").await;
    let voices = Arc::new(Voices::default());
    voices.vectors.lock().unwrap().extend([
        (("system".to_string(), 5000), NEAR_PERSON),
        (("mic".to_string(), 10_000), NEAR_PERSON),
    ]);
    let report = rematch_service(&f, voices.clone())
        .rematch(rematch_input(&Default::default()))
        .await
        .unwrap();
    let local = compared(&report, "local").0;
    assert_eq!((local.start_ms, local.end_ms), (10_000, 14_000));
    assert_eq!(local.track_id, "mic");
    assert_eq!(local.speaker_run_id, "speakers-mic");
    assert_ne!(local.id, compared(&report, "remote").0.id);
    assert_eq!(report.counts.suggested, 2);
    for segment in ["both-remote", "both-local", "heard"] {
        assert_eq!(skipped(&report, segment), RematchSkip::CompetingSpeech);
    }
    assert_eq!(voices.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn rematch_again_uses_a_newly_verified_clip_under_the_same_evidence_id() {
    let f = rematch_fixture(false, &[("turn", "system", 5000, 9000)]).await;
    detected(&f, "system", &[(5000, 9000, "anonymous-0")]).await;
    let voices = Arc::new(Voices::default());
    voices
        .vectors
        .lock()
        .unwrap()
        .insert(("system".into(), 5000), NEAR_PERSON);
    let service = rematch_service(&f, voices);
    let first = service
        .rematch(rematch_input(&Default::default()))
        .await
        .unwrap();
    let (first_evidence, comparison) = compared(&first, "turn");
    assert_eq!(
        comparison.unresolved,
        Some(ReviewUnresolved::NoCompatibleReferences)
    );
    verified(&f, "later", "r0", "r0-system", "system").await;
    let second = service
        .rematch(rematch_input(&Default::default()))
        .await
        .unwrap();
    let (second_evidence, comparison) = compared(&second, "turn");
    assert_eq!(comparison.unresolved, None);
    assert_eq!(first_evidence.id, second_evidence.id);
    assert_ne!(
        first_evidence.reference_fingerprint,
        second_evidence.reference_fingerprint
    );
}

#[tokio::test]
async fn rematch_stops_when_cancelled_or_when_the_evidence_changes() {
    let f = rematch_fixture(
        false,
        &[
            ("first", "system", 5000, 9000),
            ("second", "system", 10_000, 14_000),
        ],
    )
    .await;
    detected(&f, "system", &[(0, 14_000, "anonymous-0")]).await;
    let voices = Arc::new(Voices::default());
    voices.vectors.lock().unwrap().extend([
        (("system".to_string(), 5000), NEAR_PERSON),
        (("system".to_string(), 10_000), STRANGER),
    ]);
    let cancel = Arc::new(AtomicBool::new(true));
    let service = rematch_service(&f, voices.clone());
    let stopped = service.rematch(rematch_input(&cancel)).await.unwrap_err();
    assert_eq!(stopped.kind(), "cancelled");
    assert_eq!(voices.calls.load(Ordering::SeqCst), 0);

    cancel.store(false, Ordering::SeqCst);
    let before = retained(&f).await;
    voices.stall.store(true, Ordering::SeqCst);
    let running = tokio::spawn({
        let service = service.clone();
        let input = rematch_input(&cancel);
        async move { service.rematch(input).await }
    });
    voices.started.notified().await;
    cancel.store(true, Ordering::SeqCst);
    voices.release.notify_one();
    assert_eq!(running.await.unwrap().unwrap_err().kind(), "cancelled");
    assert_eq!(voices.calls.load(Ordering::SeqCst), 1);
    assert_eq!(retained(&f).await, before);

    cancel.store(false, Ordering::SeqCst);
    voices.stall.store(true, Ordering::SeqCst);
    let running = tokio::spawn({
        let input = rematch_input(&cancel);
        async move { service.rematch(input).await }
    });
    voices.started.notified().await;
    rematch_speakers(&f)
        .correct(CorrectSegmentInput {
            segment_id: "second".into(),
            profile_id: None,
            text: None,
            action: "unknown".into(),
        })
        .await
        .unwrap();
    voices.release.notify_one();
    assert_eq!(running.await.unwrap().unwrap_err().kind(), "conflict");
}

#[tokio::test]
async fn rematch_refuses_output_that_is_not_the_verified_model_from_the_first_result() {
    let f = rematch_fixture(false, &[("turn", "system", 5000, 9000)]).await;
    detected(&f, "system", &[(5000, 9000, "anonymous-0")]).await;
    let space = "wespeaker-voxceleb-resnet34";
    for (n, (model, revision)) in [
        (space, "0:speakrs-0.7.0:masked-window-v1:cpu"),
        (space, "1:speakrs-0.7.0:masked-window-v1:coreml"),
        (space, "1:speakrs-0.7.0:cpu"),
        (space, "1"),
        (REDIMNET2_B2, VOICE_REVISION),
    ]
    .into_iter()
    .enumerate()
    {
        // A stored clip with the same label would otherwise score.
        f.store
            .enroll(&VoiceExample {
                id: format!("mislabeled-{n}"),
                profile_id: "fixture-person".into(),
                recording_id: "r0".into(),
                track_id: "r0-system".into(),
                start_ms: 0,
                end_ms: 4000,
                model: model.into(),
                revision: revision.into(),
                capture_domain: "system".into(),
                vector: PERSON.into(),
                verified_at: now(),
            })
            .await
            .unwrap();
        let voices = Arc::new(Voices::default());
        voices
            .vectors
            .lock()
            .unwrap()
            .insert(("system".into(), 5000), NEAR_PERSON);
        voices
            .mislabeled
            .lock()
            .unwrap()
            .insert(5000, (model.into(), revision.into()));
        let before = retained(&f).await;
        let error = rematch_service(&f, voices.clone())
            .rematch(rematch_input(&Default::default()))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "embedding_mismatch", "{model} {revision}");
        assert_eq!(voices.calls.load(Ordering::SeqCst), 1);
        assert_eq!(retained(&f).await, before);
    }
}

#[tokio::test]
async fn rematch_refuses_a_later_output_from_another_revision() {
    let f = rematch_fixture(
        false,
        &[
            ("first", "system", 5000, 9000),
            ("second", "system", 10_000, 14_000),
        ],
    )
    .await;
    detected(&f, "system", &[(0, 14_000, "anonymous-0")]).await;
    let voices = Arc::new(Voices::default());
    voices.vectors.lock().unwrap().extend([
        (("system".to_string(), 5000), NEAR_PERSON),
        (("system".to_string(), 10_000), STRANGER),
    ]);
    voices.mislabeled.lock().unwrap().insert(
        10_000,
        ("wespeaker-voxceleb-resnet34".into(), "stale".into()),
    );
    let error = rematch_service(&f, voices)
        .rematch(rematch_input(&Default::default()))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "embedding_mismatch");
}

#[tokio::test]
async fn rematch_does_not_treat_a_damaged_other_source_as_silent() {
    let f = rematch_fixture(true, &[("remote", "system", 5000, 9000)]).await;
    detected(&f, "system", &[(5000, 9000, "anonymous-0")]).await;
    let mut damaged = ProcessingRun {
        id: "speakers-mic".into(),
        recording_id: "r".into(),
        kind: "diarization".into(),
        model: "diari".into(),
        model_revision: "1".into(),
        status: "running".into(),
        started_at: now(),
        completed_at: None,
        configuration: json!({"track":{"id":"mic"},"request":{}}),
        result: json!({}),
        error: None,
    };
    f.store.start(&damaged).await.unwrap();
    damaged.status = "completed".into();
    damaged.result = json!({"intervals":"unreadable"});
    f.store.finish(&damaged, &[]).await.unwrap();
    let voices = Arc::new(Voices::default());
    let report = rematch_service(&f, voices.clone())
        .rematch(rematch_input(&Default::default()))
        .await
        .unwrap();
    assert_eq!(
        skipped(&report, "remote"),
        RematchSkip::OtherSourceUnverifiable
    );
    assert_eq!(voices.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn rematch_accepts_only_the_identity_each_runtime_model_reports() {
    use jesinia_domain::recognition::embedding_identity;
    assert_eq!(
        embedding_identity("speakrs-community-1-cpu", "1"),
        Some(("wespeaker-voxceleb-resnet34", VOICE_REVISION.to_string()))
    );
    assert_eq!(
        embedding_identity("speakrs-community-1-coreml", "1"),
        Some((
            "wespeaker-voxceleb-resnet34",
            "1:speakrs-0.7.0:masked-window-v1:coreml".to_string()
        ))
    );
    assert_eq!(
        embedding_identity(REDIMNET2_B2, "1"),
        Some((REDIMNET2_B2, "1:onnx-cpu:waveform16k-v1".to_string()))
    );
    assert_eq!(embedding_identity("embed", "1"), None);
}

fn rematch_history(f: &Fixture) -> RematchHistoryService {
    let db = f.tmp.path().join("db");
    RematchHistoryService::new(
        f.store.clone(),
        f.models.clone(),
        Arc::new(jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(&db)),
        f.store.clone(),
        Arc::new(LocalAudioIdentity),
    )
}
/// A turn chosen by a person, one to compare and one too short.
async fn rematch_history_fixture() -> (Fixture, Arc<Voices>) {
    let f = rematch_fixture(
        false,
        &[
            ("chosen", "system", 0, 4000),
            ("turn", "system", 5000, 9000),
            ("short", "system", 10_000, 11_000),
        ],
    )
    .await;
    detected(&f, "system", &[(0, 11_000, "anonymous-0")]).await;
    rematch_speakers(&f)
        .correct(CorrectSegmentInput {
            segment_id: "chosen".into(),
            profile_id: Some("fixture-person".into()),
            text: None,
            action: "assign".into(),
        })
        .await
        .unwrap();
    let voices = Arc::new(Voices::default());
    voices
        .vectors
        .lock()
        .unwrap()
        .insert(("system".into(), 5000), NEAR_PERSON);
    (f, voices)
}
async fn rematch_once(f: &Fixture, voices: &Arc<Voices>) -> RematchReport {
    rematch_service(f, voices.clone())
        .rematch(rematch_input(&Default::default()))
        .await
        .unwrap()
}

#[tokio::test]
async fn rematch_history_keeps_two_passes_across_reopen_and_saves_a_retry_once() {
    let (f, voices) = rematch_history_fixture().await;
    let history = rematch_history(&f);
    let first = rematch_once(&f, &voices).await;
    let saved_first = history.save(&first).await.unwrap();
    let counts = saved_first.counts();
    assert_eq!(
        (counts.segments, counts.confirmed, counts.compared),
        (3, 1, 1)
    );
    assert_eq!(
        (counts.suggested, counts.unresolved, counts.skipped),
        (0, 1, 1)
    );

    verified(&f, "later", "r0", "r0-system", "system").await;
    let second = rematch_once(&f, &voices).await;
    let before = retained(&f).await;
    let saved = history.save(&second).await.unwrap();
    assert_eq!(history.save(&second).await.unwrap(), saved);
    assert_eq!(history.save(&first).await.unwrap(), saved_first);
    let counts = saved.counts();
    assert_eq!((counts.suggested, counts.newly_suggested), (1, 1));
    assert_eq!(
        counts.profiles,
        vec![RematchProfileCounts {
            profile_id: Some("fixture-person".into()),
            confirmed: 1,
            suggested: 1,
            newly_suggested: 1,
        }]
    );

    // A deliberate later run is kept, and its suggestion is no longer new.
    let third = rematch_once(&f, &voices).await;
    assert_ne!(third.pass_id, second.pass_id);
    let saved_third = history.save(&third).await.unwrap();
    let counts = saved_third.counts();
    assert_eq!((counts.suggested, counts.newly_suggested), (1, 0));
    assert_eq!(retained(&f).await, before);

    let reopened = Arc::new(SqliteStore::new(
        open_existing(&f.tmp.path().join("db")).await.unwrap(),
    ));
    let passes = reopened.latest_rematch_passes("r").await.unwrap();
    assert_eq!(passes, vec![saved_third, saved]);
    assert_eq!(
        reopened.rematch_pass(&first.pass_id).await.unwrap(),
        Some(saved_first)
    );

    // Removing the person clears the name without losing the counts.
    f.store.delete_profile("fixture-person").await.unwrap();
    let latest = history.load("r").await.unwrap().latest.unwrap();
    assert!(latest.outcomes.iter().all(|o| o.profile_id.is_none()));
    assert_eq!(latest.counts().suggested, 1);
}

#[tokio::test]
async fn rematch_history_refuses_stale_passes_and_keeps_the_previous_result() {
    let (f, voices) = rematch_history_fixture().await;
    let history = rematch_history(&f);
    let kept = history
        .save(&rematch_once(&f, &voices).await)
        .await
        .unwrap();

    // Two passes start from the same history; only the first to save wins.
    let older = rematch_once(&f, &voices).await;
    let newer = rematch_once(&f, &voices).await;
    let newer = history.save(&newer).await.unwrap();
    assert_eq!(history.save(&older).await.unwrap_err().kind(), "conflict");

    // Evidence that changes after a pass makes it unsaveable.
    let outdated = rematch_once(&f, &voices).await;
    verified(&f, "later", "r0", "r0-system", "system").await;
    assert_eq!(
        history.save(&outdated).await.unwrap_err().kind(),
        "conflict"
    );

    // A changed voice model does too.
    let outdated = rematch_once(&f, &voices).await;
    *f.models.revision.lock().unwrap() = "2".into();
    assert_eq!(
        history.save(&outdated).await.unwrap_err().kind(),
        "conflict"
    );
    *f.models.revision.lock().unwrap() = "1".into();

    // A failed pass yields nothing to save.
    voices.vectors.lock().unwrap().clear();
    assert!(
        rematch_service(&f, voices.clone())
            .rematch(rematch_input(&Default::default()))
            .await
            .is_err()
    );

    let loaded = history.load("r").await.unwrap();
    assert_eq!(loaded.latest, Some(newer));
    assert_eq!(loaded.previous, Some(kept));
    assert!(
        f.store
            .rematch_pass(&older.pass_id)
            .await
            .unwrap()
            .is_none()
    );
}

fn rematch_review(f: &Fixture) -> RematchReviewService {
    RematchReviewService::new(f.store.clone(), Arc::new(LocalAudioIdentity))
}
/// Two turns that a verified clip elsewhere can name, with a pass saved.
async fn rematch_review_fixture() -> (Fixture, Arc<Voices>) {
    let f = rematch_fixture(
        false,
        &[
            ("first", "system", 5000, 9000),
            ("second", "system", 10_000, 14_000),
        ],
    )
    .await;
    detected(&f, "system", &[(5000, 14_000, "anonymous-0")]).await;
    verified(&f, "elsewhere", "r0", "r0-system", "system").await;
    let voices = Arc::new(Voices::default());
    voices.vectors.lock().unwrap().extend([
        (("system".to_string(), 5000), NEAR_PERSON),
        (("system".to_string(), 10_000), NEAR_PERSON),
    ]);
    saved_pass(&f, &voices).await;
    (f, voices)
}
async fn saved_pass(f: &Fixture, voices: &Arc<Voices>) -> SavedRematchPass {
    let report = rematch_once(f, voices).await;
    rematch_history(f).save(&report).await.unwrap()
}
async fn open_turns(f: &Fixture) -> Vec<String> {
    rematch_review(f)
        .candidates("r")
        .await
        .unwrap()
        .into_iter()
        .map(|candidate| candidate.segment_id)
        .collect()
}
async fn edit_turn(f: &Fixture, segment: &str, action: &str, text: Option<&str>) {
    rematch_speakers(f)
        .correct(CorrectSegmentInput {
            segment_id: segment.into(),
            profile_id: (action == "assign").then(|| "fixture-person".into()),
            text: text.map(str::to_owned),
            action: action.into(),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn rematch_review_rejection_outlasts_reopen_and_rerun_until_undone() {
    let (f, voices) = rematch_review_fixture().await;
    edit_turn(&f, "first", "text", Some("Edited words")).await;
    let review = rematch_review(&f);
    let candidates = review.candidates("r").await.unwrap();
    assert_eq!(candidates.len(), 2);
    let first = candidates[0].clone();
    assert_eq!(first.segment_id, "first");
    assert_eq!(first.profile_id, "fixture-person");
    assert_eq!(
        (first.interval.start_ms, first.interval.duration_ms),
        (5000, 4000)
    );
    let examples = json!(f.store.examples(None).await.unwrap());
    let rejection = review
        .reject(RejectRematchInput {
            candidate: first.clone(),
        })
        .await
        .unwrap();
    // A repeated click cannot add a second rejection.
    let repeated = review
        .reject(RejectRematchInput { candidate: first })
        .await
        .unwrap_err();
    assert_eq!(repeated.kind(), "conflict");
    assert_eq!(open_turns(&f).await, ["second"]);
    let detail = f.store.detail("r").await.unwrap().unwrap();
    let state = jesinia_domain::corrections::resolve("first", &detail.corrections);
    assert_eq!(state.text.as_deref(), Some("Edited words"));
    assert!(matches!(
        state.speaker,
        Some(jesinia_domain::corrections::SpeakerOverride::Unknown)
    ));
    assert_eq!(json!(f.store.examples(None).await.unwrap()), examples);
    assert!(f.store.suggestions(None).await.unwrap().is_empty());

    let rerun = saved_pass(&f, &voices).await;
    assert_eq!(rerun.counts().suggested, 1);
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&f.tmp.path().join("db")).await.unwrap(),
    ));
    let review = RematchReviewService::new(reopened, Arc::new(LocalAudioIdentity));
    assert_eq!(review.candidates("r").await.unwrap().len(), 1);

    review.undo_rejection(&rejection).await.unwrap();
    assert_eq!(
        review.undo_rejection(&rejection).await.unwrap_err().kind(),
        "conflict"
    );
    // Eligible again: the next pass suggests it.
    assert_eq!(saved_pass(&f, &voices).await.counts().suggested, 2);
    assert_eq!(open_turns(&f).await, ["first", "second"]);
    let detail = f.store.detail("r").await.unwrap().unwrap();
    let state = jesinia_domain::corrections::resolve("first", &detail.corrections);
    assert_eq!(state.text.as_deref(), Some("Edited words"));
    assert!(state.speaker.is_none());
}

#[tokio::test]
async fn rematch_review_refuses_stale_choices_and_protects_later_edits() {
    let (f, voices) = rematch_review_fixture().await;
    let review = rematch_review(&f);
    let first = |candidates: Vec<RematchCandidate>| candidates.into_iter().next().unwrap();
    let reject = |candidate| RejectRematchInput { candidate };

    // An edit to the same turn needs a fresh review; one elsewhere does not.
    let listed = first(review.candidates("r").await.unwrap());
    edit_turn(&f, "first", "text", Some("Changed meanwhile")).await;
    assert_eq!(
        review.reject(reject(listed)).await.unwrap_err().kind(),
        "conflict"
    );
    let listed = first(review.candidates("r").await.unwrap());
    edit_turn(&f, "second", "text", Some("Other turn")).await;
    let rejection = review.reject(reject(listed)).await.unwrap();
    edit_turn(&f, "first", "assign", None).await;
    assert_eq!(
        review.undo_rejection(&rejection).await.unwrap_err().kind(),
        "conflict"
    );

    // A newer pass supersedes what was listed.
    let listed = first(review.candidates("r").await.unwrap());
    assert_eq!(listed.segment_id, "second");
    saved_pass(&f, &voices).await;
    assert_eq!(
        review.reject(reject(listed)).await.unwrap_err().kind(),
        "conflict"
    );
    let detail = f.store.detail("r").await.unwrap().unwrap();
    assert!(
        detail
            .corrections
            .iter()
            .filter(|c| c.segment_id == "second")
            .all(|c| c.action == "text")
    );
}

#[tokio::test]
async fn rematch_candidate_queue_keeps_candidate_identity_and_rejects_replaced_pass() {
    let (f, voices) = rematch_review_fixture().await;
    let candidates = rematch_review(&f).candidates("r").await.unwrap();
    let candidate = candidates
        .into_iter()
        .find(|candidate| candidate.segment_id == "first")
        .unwrap();
    f.store
        .create_profile(&SpeakerProfile {
            id: "replacement-person".into(),
            name: "Replacement".into(),
            created_at: now(),
        })
        .await
        .unwrap();
    let detail = f.store.detail("r").await.unwrap().unwrap();
    let item = EnqueueSpeakerDecision::from_rematch_candidate(
        "rematch-queue-1".into(),
        "r".into(),
        &candidate,
        SuggestionQueueAction::Replace,
        Some("replacement-person".into()),
        &detail,
        "2026-01-01T00:00:00Z".into(),
    )
    .unwrap();
    let EnqueueSpeakerDecisionOutcome::Enqueued(stored) =
        f.store.enqueue_speaker_decision(&item).await.unwrap()
    else {
        panic!("candidate was not queued");
    };
    let SpeakerDecisionKind::Suggestion {
        candidate: queued,
        action,
        replacement_profile_id,
    } = &stored.decision
    else {
        panic!("candidate kind did not persist");
    };
    assert_eq!(
        queued.as_ref(),
        &QueuedRematchCandidate::from_reviewed(&candidate)
    );
    assert_eq!(queued.pass_id, candidate.pass_id);
    assert_eq!(queued.proposed_profile_id, "fixture-person");
    assert_eq!(queued.evidence, candidate.evidence);
    assert_eq!(queued.interval, candidate.interval);
    assert_eq!(queued.decisions, 0);
    assert_eq!(*action, SuggestionQueueAction::Replace);
    assert_eq!(
        replacement_profile_id.as_deref(),
        Some("replacement-person")
    );
    assert_ne!(
        replacement_profile_id.as_deref(),
        Some(queued.proposed_profile_id.as_str())
    );

    let mut missing_replacement = item.clone();
    missing_replacement.id = "rematch-queue-missing-replacement".into();
    missing_replacement.decision = SpeakerDecisionKind::Suggestion {
        candidate: Box::new(queued.as_ref().clone()),
        action: SuggestionQueueAction::Replace,
        replacement_profile_id: None,
    };
    assert!(
        f.store
            .enqueue_speaker_decision(&missing_replacement)
            .await
            .is_err()
    );
    let mut same_replacement = missing_replacement;
    same_replacement.id = "rematch-queue-same-replacement".into();
    same_replacement.decision = SpeakerDecisionKind::Suggestion {
        candidate: Box::new(queued.as_ref().clone()),
        action: SuggestionQueueAction::Replace,
        replacement_profile_id: Some(queued.proposed_profile_id.clone()),
    };
    assert!(
        f.store
            .enqueue_speaker_decision(&same_replacement)
            .await
            .is_err()
    );

    let claimed = f
        .store
        .claim_next_speaker_decision("worker-a", "2026-01-01T00:01:00Z", "2026-01-01T00:10:00Z")
        .await
        .unwrap()
        .expect("rematch decision claimed");
    assert_eq!(claimed.id, "rematch-queue-1");
    let token = claimed.claim.as_ref().unwrap().token.clone();
    let mut unit = f.store.begin_enrollment().await.unwrap();
    assert!(matches!(
        f.store
            .preflight_speaker_decision(&mut unit, "rematch-queue-1", &token)
            .await
            .unwrap(),
        SpeakerDecisionPreflight::Ready(_)
    ));
    drop(unit);

    // A newer saved pass supersedes the reviewed candidate, even if it suggests
    // the same person again. No completion may claim Applied from the old pass.
    saved_pass(&f, &voices).await;
    let mut unit = f.store.begin_enrollment().await.unwrap();
    assert_eq!(
        f.store
            .preflight_speaker_decision(&mut unit, "rematch-queue-1", &token)
            .await
            .unwrap(),
        SpeakerDecisionPreflight::StaleTarget
    );
    assert_eq!(
        f.store
            .complete_speaker_decision(
                &mut unit,
                &CompleteSpeakerDecisionInput {
                    id: "rematch-queue-1".into(),
                    claim_token: token,
                    settled_at: "2026-01-01T00:02:00Z".into(),
                    correction_ids: vec!["fabricated".into()],
                },
            )
            .await
            .unwrap(),
        CompleteSpeakerDecisionOutcome::StaleTarget
    );
    drop(unit);
}

#[tokio::test]
async fn rematch_review_hides_suggestions_whose_support_changed() {
    let (f, voices) = rematch_review_fixture().await;
    edit_turn(&f, "first", "assign", None).await;
    assert_eq!(open_turns(&f).await, ["second"]);

    detected_as(
        &f,
        "speakers-again",
        "system",
        &[(5000, 14_000, "anonymous-0")],
    )
    .await;
    assert!(open_turns(&f).await.is_empty());
    saved_pass(&f, &voices).await;
    assert_eq!(open_turns(&f).await, ["second"]);

    f.store.remove_example("elsewhere").await.unwrap();
    assert!(open_turns(&f).await.is_empty());
    verified(&f, "restored", "r0", "r0-system", "system").await;
    assert_eq!(open_turns(&f).await, ["second"]);

    let audio = f.tmp.path().join("system");
    let original = std::fs::read(&audio).unwrap();
    std::fs::write(&audio, b"different synthetic audio").unwrap();
    assert!(open_turns(&f).await.is_empty());
    std::fs::write(&audio, original).unwrap();

    f.store.delete_profile("fixture-person").await.unwrap();
    assert!(open_turns(&f).await.is_empty());
}

#[tokio::test]
async fn rematch_review_lists_a_long_meeting_and_rejects_one_turn() {
    const TURNS: i64 = 845;
    let ids: Vec<String> = (0..TURNS).map(|n| format!("turn-{n:03}")).collect();
    let turns: Vec<_> = ids
        .iter()
        .zip(0..)
        .map(|(id, n)| (id.as_str(), "system", n * 5000, n * 5000 + 4000))
        .collect();
    let f = rematch_fixture_lasting(false, &turns, TURNS * 5000).await;
    // As many speaker intervals as turns, the payload a listing reads once.
    let voices_heard: Vec<_> = turns
        .iter()
        .map(|(_, _, start, end)| (*start, *end, "anonymous-0"))
        .collect();
    detected(&f, "system", &voices_heard).await;
    verified(&f, "elsewhere", "r0", "r0-system", "system").await;
    let voices = Arc::new(Voices::default());
    voices.vectors.lock().unwrap().extend(
        turns
            .iter()
            .map(|(_, _, start, _)| (("system".to_string(), *start), NEAR_PERSON)),
    );
    saved_pass(&f, &voices).await;

    let review = rematch_review(&f);
    let candidates = review.candidates("r").await.unwrap();
    assert_eq!(candidates.len(), ids.len());
    for (candidate, (id, _, start, _)) in candidates.iter().zip(&turns) {
        assert_eq!(candidate.segment_id, *id);
        assert_eq!(
            (candidate.interval.start_ms, candidate.interval.duration_ms),
            (*start, 4000)
        );
    }
    let chosen = candidates[422].clone();
    review
        .reject(RejectRematchInput {
            candidate: chosen.clone(),
        })
        .await
        .unwrap();
    let remaining = review.candidates("r").await.unwrap();
    assert_eq!(remaining.len(), ids.len() - 1);
    assert!(remaining.iter().all(|c| c.segment_id != chosen.segment_id));
}

fn rematch_confirm(f: &Fixture) -> RematchConfirmService {
    RematchConfirmService::new(rematch_review(f), rematch_speakers(f))
}
fn answer(candidate: &RematchCandidate, profile_id: &str) -> ConfirmRematchInput {
    ConfirmRematchInput {
        candidate: candidate.clone(),
        profile_id: profile_id.into(),
        confirmed: true,
    }
}
async fn open_suggestions(f: &Fixture) -> Vec<RematchCandidate> {
    rematch_review(f).candidates("r").await.unwrap()
}
async fn turn_decisions(f: &Fixture, segment: &str) -> Vec<(String, Option<String>)> {
    f.store
        .detail("r")
        .await
        .unwrap()
        .unwrap()
        .corrections
        .into_iter()
        .filter(|c| c.segment_id == segment)
        .map(|c| (c.action, c.profile_id))
        .collect()
}
/// Who each verified clip from this recording belongs to.
async fn taught_here(f: &Fixture) -> Vec<String> {
    f.store
        .examples(None)
        .await
        .unwrap()
        .into_iter()
        .filter(|example| example.recording_id == "r")
        .map(|example| example.profile_id)
        .collect()
}
fn assigned(profile: &str) -> Vec<(String, Option<String>)> {
    vec![("assign".into(), Some(profile.into()))]
}

#[tokio::test]
async fn rematch_confirm_names_and_teaches_the_suggested_or_a_chosen_person_once() {
    let (f, _) = rematch_review_fixture().await;
    f.store
        .create_profile(&SpeakerProfile {
            id: "other-person".into(),
            name: "Another synthetic identity".into(),
            created_at: now(),
        })
        .await
        .unwrap();
    let confirm = rematch_confirm(&f);
    let listed = open_suggestions(&f).await;

    let mut unconfirmed = answer(&listed[0], "fixture-person");
    unconfirmed.confirmed = false;
    let refused = confirm.confirm(unconfirmed).await.unwrap_err();
    assert_eq!(refused.kind(), "confirmation_required");
    assert!(matches!(
        confirm.confirm(answer(&listed[0], "nobody")).await,
        Err(ConfirmRematchError::Assignment(
            AssignSpeakerError::NotFound(_)
        ))
    ));
    assert!(turn_decisions(&f, "first").await.is_empty());
    assert!(taught_here(&f).await.is_empty());

    let accepted = confirm
        .confirm(answer(&listed[0], "fixture-person"))
        .await
        .unwrap();
    assert!(matches!(accepted.teaching, TeachingOutcome::Saved(_)));
    let repeated = confirm
        .confirm(answer(&listed[0], "fixture-person"))
        .await
        .unwrap_err();
    assert_eq!(repeated.kind(), "conflict");
    assert_eq!(
        turn_decisions(&f, "first").await,
        assigned("fixture-person")
    );
    assert_eq!(open_turns(&f).await, ["second"]);

    // The reviewer hears someone else.
    let corrected = confirm
        .confirm(answer(&listed[1], "other-person"))
        .await
        .unwrap();
    assert!(matches!(corrected.teaching, TeachingOutcome::Saved(_)));
    assert_eq!(turn_decisions(&f, "second").await, assigned("other-person"));
    let mut taught = taught_here(&f).await;
    taught.sort();
    assert_eq!(taught, ["fixture-person", "other-person"]);
    assert!(open_turns(&f).await.is_empty());

    // Ordinary undo removes the name and what it taught.
    rematch_speakers(&f).undo("first").await.unwrap();
    assert_eq!(taught_here(&f).await, ["other-person"]);
}

async fn refused_as_stale(f: &Fixture, candidate: &RematchCandidate) {
    let error = rematch_confirm(f)
        .confirm(answer(candidate, "fixture-person"))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "conflict");
}

#[tokio::test]
async fn rematch_confirm_refuses_stale_passes_changed_audio_and_rejected_turns() {
    let (f, voices) = rematch_review_fixture().await;
    let listed = open_suggestions(&f).await;
    saved_pass(&f, &voices).await;
    refused_as_stale(&f, &listed[0]).await;

    let listed = open_suggestions(&f).await;
    let audio = f.tmp.path().join("system");
    let original = std::fs::read(&audio).unwrap();
    std::fs::write(&audio, b"different synthetic audio").unwrap();
    refused_as_stale(&f, &listed[0]).await;
    assert!(turn_decisions(&f, "first").await.is_empty());
    // A source rewritten with the same bytes still has a new modified time.
    std::fs::write(&audio, original).unwrap();
    assert!(taught_here(&f).await.is_empty());

    let (f, _) = rematch_review_fixture().await;
    let listed = open_suggestions(&f).await;
    let review = rematch_review(&f);
    let rejection = review
        .reject(RejectRematchInput {
            candidate: listed[0].clone(),
        })
        .await
        .unwrap();
    let error = rematch_confirm(&f)
        .confirm(answer(&listed[0], "fixture-person"))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "conflict");
    review.undo_rejection(&rejection).await.unwrap();
    // What was listed before the rejection stays stale after its undo.
    let error = rematch_confirm(&f)
        .confirm(answer(&listed[0], "fixture-person"))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "conflict");
    let fresh = open_suggestions(&f).await;
    let accepted = rematch_confirm(&f)
        .confirm(answer(&fresh[0], "fixture-person"))
        .await
        .unwrap();
    assert!(matches!(accepted.teaching, TeachingOutcome::Saved(_)));
}

#[tokio::test]
async fn rematch_confirm_keeps_the_name_when_teaching_must_be_retried() {
    let (f, _) = rematch_review_fixture().await;
    let listed = open_suggestions(&f).await;
    f.engine.fail_embedding.store(1, Ordering::SeqCst);
    let result = rematch_confirm(&f)
        .confirm(answer(&listed[0], "fixture-person"))
        .await
        .unwrap();
    let TeachingOutcome::Retryable { retry, .. } = result.teaching else {
        panic!("expected a retryable outcome: {:?}", result.teaching)
    };
    assert_eq!(
        turn_decisions(&f, "first").await,
        assigned("fixture-person")
    );
    assert!(taught_here(&f).await.is_empty());
    assert!(matches!(
        rematch_speakers(&f).retry_teaching(&retry).await,
        TeachingOutcome::Saved(_)
    ));
    assert_eq!(
        turn_decisions(&f, "first").await,
        assigned("fixture-person")
    );
    assert_eq!(taught_here(&f).await, ["fixture-person"]);
}

fn queue_rematch_executor(
    f: &Fixture,
    voices: Arc<Voices>,
) -> Arc<SpeakerDecisionExecutor<SqliteStore>> {
    let db = f.tmp.path().join("db");
    Arc::new(SpeakerDecisionExecutor::new(
        f.store.clone(),
        f.store.clone(),
        f.store.clone(),
        voices,
        f.models.clone(),
        Arc::new(LocalAudioIdentity),
        Arc::new(jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(&db)),
    ))
}

async fn enqueue_suggestion(
    f: &Fixture,
    id: &str,
    candidate: &RematchCandidate,
    action: SuggestionQueueAction,
    replacement_profile_id: Option<&str>,
) {
    let detail = f.store.detail("r").await.unwrap().unwrap();
    let item = EnqueueSpeakerDecision::from_rematch_candidate(
        id.into(),
        "r".into(),
        candidate,
        action,
        replacement_profile_id.map(str::to_owned),
        &detail,
        "2026-01-01T00:00:00Z".into(),
    )
    .unwrap();
    assert!(matches!(
        f.store.enqueue_speaker_decision(&item).await.unwrap(),
        EnqueueSpeakerDecisionOutcome::Enqueued(_)
    ));
}

async fn claim_queue(f: &Fixture, id: &str) -> String {
    let entry = f
        .store
        .claim_next_speaker_decision("worker", "2026-01-01T00:00:00Z", "2026-01-01T00:01:00Z")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.id, id);
    entry.claim.unwrap().token
}

fn spawn_queue_execution(
    executor: Arc<SpeakerDecisionExecutor<SqliteStore>>,
    id: &str,
    token: &str,
) -> tokio::task::JoinHandle<Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError>> {
    let input = ExecuteSpeakerDecisionInput {
        decision_id: id.into(),
        claim_token: token.into(),
    };
    tokio::spawn(async move { executor.execute_claimed(input).await })
}

async fn queue_entry(f: &Fixture, id: &str) -> SpeakerDecisionQueueEntry {
    f.store.speaker_decision_entry(id).await.unwrap().unwrap()
}

fn first_suggestion(candidates: Vec<RematchCandidate>, segment: &str) -> RematchCandidate {
    candidates
        .into_iter()
        .find(|candidate| candidate.segment_id == segment)
        .unwrap()
}

#[tokio::test]
async fn queued_rematch_accept_names_and_teaches_the_confirmed_suggestion() {
    let (f, voices) = rematch_review_fixture().await;
    let candidate = first_suggestion(open_suggestions(&f).await, "first");
    enqueue_suggestion(
        &f,
        "queue-accept",
        &candidate,
        SuggestionQueueAction::Accept,
        None,
    )
    .await;
    let token = claim_queue(&f, "queue-accept").await;
    let outcome = queue_rematch_executor(&f, voices)
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "queue-accept".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    let SpeakerDecisionExecution::Applied {
        correction_id,
        example,
        already_present,
    } = outcome
    else {
        panic!("expected applied suggestion acceptance");
    };
    assert!(!already_present);
    assert_eq!(example.profile_id, "fixture-person");
    assert_eq!(
        turn_decisions(&f, "first").await,
        assigned("fixture-person")
    );
    assert_eq!(taught_here(&f).await, ["fixture-person"]);
    assert_eq!(open_turns(&f).await, ["second"]);
    let entry = queue_entry(&f, "queue-accept").await;
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert_eq!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Applied {
            correction_ids: vec![correction_id],
        })
    );
}

#[tokio::test]
async fn queued_rematch_replace_teaches_only_the_explicitly_chosen_person() {
    let (f, voices) = rematch_review_fixture().await;
    f.store
        .create_profile(&SpeakerProfile {
            id: "other-person".into(),
            name: "Another synthetic identity".into(),
            created_at: now(),
        })
        .await
        .unwrap();
    let candidate = first_suggestion(open_suggestions(&f).await, "first");
    let proposed_person_examples = f
        .store
        .examples(Some("fixture-person"))
        .await
        .unwrap()
        .len();
    enqueue_suggestion(
        &f,
        "queue-replace",
        &candidate,
        SuggestionQueueAction::Replace,
        Some("other-person"),
    )
    .await;
    let token = claim_queue(&f, "queue-replace").await;
    let outcome = queue_rematch_executor(&f, voices)
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "queue-replace".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    let SpeakerDecisionExecution::Applied {
        correction_id,
        example,
        already_present,
    } = outcome
    else {
        panic!("expected applied suggestion replacement");
    };
    assert!(!already_present);
    assert_eq!(example.profile_id, "other-person");
    assert_eq!(
        turn_decisions(&f, "first").await,
        vec![("assign".into(), Some("other-person".into()))]
    );
    assert_eq!(taught_here(&f).await, ["other-person"]);
    assert_eq!(
        f.store
            .examples(Some("fixture-person"))
            .await
            .unwrap()
            .len(),
        proposed_person_examples
    );
    let entry = queue_entry(&f, "queue-replace").await;
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert_eq!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Applied {
            correction_ids: vec![correction_id],
        })
    );
}

#[tokio::test]
async fn queued_rematch_refuses_a_pass_replaced_mid_inference() {
    let (f, voices) = rematch_review_fixture().await;
    let candidate = first_suggestion(open_suggestions(&f).await, "first");
    enqueue_suggestion(
        &f,
        "queue-replaced",
        &candidate,
        SuggestionQueueAction::Accept,
        None,
    )
    .await;
    let token = claim_queue(&f, "queue-replaced").await;
    voices.stall.store(true, Ordering::SeqCst);
    let task = spawn_queue_execution(
        queue_rematch_executor(&f, voices.clone()),
        "queue-replaced",
        &token,
    );
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        voices.started.notified(),
    )
    .await
    .unwrap();
    saved_pass(&f, &voices).await;
    voices.release.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Conflict { .. }
    ));
    assert!(turn_decisions(&f, "first").await.is_empty());
    assert!(taught_here(&f).await.is_empty());
    let entry = queue_entry(&f, "queue-replaced").await;
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Conflict { .. })
    ));
}

#[tokio::test]
async fn queued_rematch_refuses_a_candidate_rejected_mid_inference() {
    let (f, voices) = rematch_review_fixture().await;
    let candidate = first_suggestion(open_suggestions(&f).await, "first");
    enqueue_suggestion(
        &f,
        "queue-rejected",
        &candidate,
        SuggestionQueueAction::Accept,
        None,
    )
    .await;
    let token = claim_queue(&f, "queue-rejected").await;
    voices.stall.store(true, Ordering::SeqCst);
    let task = spawn_queue_execution(
        queue_rematch_executor(&f, voices.clone()),
        "queue-rejected",
        &token,
    );
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        voices.started.notified(),
    )
    .await
    .unwrap();
    rematch_review(&f)
        .reject(RejectRematchInput {
            candidate: candidate.clone(),
        })
        .await
        .unwrap();
    voices.release.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Conflict { .. }
    ));
    assert_eq!(
        turn_decisions(&f, "first").await,
        vec![("reject".into(), None)]
    );
    assert!(taught_here(&f).await.is_empty());
    let entry = queue_entry(&f, "queue-rejected").await;
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Conflict { .. })
    ));
}

#[tokio::test]
async fn queued_rematch_cancellation_mid_inference_leaves_no_writes() {
    let (f, voices) = rematch_review_fixture().await;
    let candidate = first_suggestion(open_suggestions(&f).await, "first");
    enqueue_suggestion(
        &f,
        "queue-cancel",
        &candidate,
        SuggestionQueueAction::Accept,
        None,
    )
    .await;
    let token = claim_queue(&f, "queue-cancel").await;
    voices.stall.store(true, Ordering::SeqCst);
    let task = spawn_queue_execution(
        queue_rematch_executor(&f, voices.clone()),
        "queue-cancel",
        &token,
    );
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        voices.started.notified(),
    )
    .await
    .unwrap();
    assert!(matches!(
        f.store
            .cancel_speaker_decision("queue-cancel", "2026-01-01T00:00:01Z")
            .await
            .unwrap(),
        CancelSpeakerDecisionOutcome::Cancelled(_)
    ));
    voices.release.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Cancelled
    ));
    assert!(turn_decisions(&f, "first").await.is_empty());
    assert!(taught_here(&f).await.is_empty());
    let entry = queue_entry(&f, "queue-cancel").await;
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Cancelled);
    assert!(entry.outcome.is_none());
}

#[tokio::test]
async fn queued_rematch_undo_removes_the_assignment_and_its_taught_example() {
    let (f, voices) = rematch_review_fixture().await;
    let candidate = first_suggestion(open_suggestions(&f).await, "first");
    enqueue_suggestion(
        &f,
        "queue-undo",
        &candidate,
        SuggestionQueueAction::Accept,
        None,
    )
    .await;
    let token = claim_queue(&f, "queue-undo").await;
    let outcome = queue_rematch_executor(&f, voices)
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "queue-undo".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    assert!(matches!(outcome, SpeakerDecisionExecution::Applied { .. }));
    assert_eq!(taught_here(&f).await, ["fixture-person"]);
    rematch_speakers(&f).undo("first").await.unwrap();
    assert_eq!(
        turn_decisions(&f, "first").await,
        vec![
            ("assign".into(), Some("fixture-person".into())),
            ("undo".into(), None),
        ]
    );
    assert!(taught_here(&f).await.is_empty());
}

#[tokio::test]
async fn queued_rematch_retry_after_transient_failure_saves_safely() {
    let (f, voices) = rematch_review_fixture().await;
    let candidate = first_suggestion(open_suggestions(&f).await, "first");
    enqueue_suggestion(
        &f,
        "queue-retry-failed",
        &candidate,
        SuggestionQueueAction::Accept,
        None,
    )
    .await;
    let token = claim_queue(&f, "queue-retry-failed").await;
    voices.fail_next.store(true, Ordering::SeqCst);
    let executor = queue_rematch_executor(&f, voices);
    let failed = executor
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "queue-retry-failed".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    assert!(matches!(failed, SpeakerDecisionExecution::Failed { .. }));
    assert!(turn_decisions(&f, "first").await.is_empty());
    assert!(taught_here(&f).await.is_empty());
    let entry = queue_entry(&f, "queue-retry-failed").await;
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Failed { .. })
    ));

    enqueue_suggestion(
        &f,
        "queue-retry",
        &candidate,
        SuggestionQueueAction::Accept,
        None,
    )
    .await;
    let token = claim_queue(&f, "queue-retry").await;
    let outcome = executor
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "queue-retry".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    assert!(matches!(outcome, SpeakerDecisionExecution::Applied { .. }));
    assert_eq!(
        turn_decisions(&f, "first").await,
        assigned("fixture-person")
    );
    assert_eq!(taught_here(&f).await, ["fixture-person"]);
}

#[tokio::test]
async fn queued_rematch_refuses_a_withdrawn_candidate_before_start() {
    let (f, voices) = rematch_review_fixture().await;
    let candidate = first_suggestion(open_suggestions(&f).await, "first");
    enqueue_suggestion(
        &f,
        "queue-withdrawn",
        &candidate,
        SuggestionQueueAction::Accept,
        None,
    )
    .await;
    let token = claim_queue(&f, "queue-withdrawn").await;
    f.store.remove_example("elsewhere").await.unwrap();
    let executor = queue_rematch_executor(&f, voices.clone());
    let calls = voices.calls.load(Ordering::SeqCst);
    let outcome = executor
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "queue-withdrawn".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    assert!(matches!(outcome, SpeakerDecisionExecution::Conflict { .. }));
    assert_eq!(voices.calls.load(Ordering::SeqCst), calls);
    assert!(turn_decisions(&f, "first").await.is_empty());
    assert!(taught_here(&f).await.is_empty());
    let entry = queue_entry(&f, "queue-withdrawn").await;
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Conflict { .. })
    ));
}

#[tokio::test]
async fn queued_suggestion_rejection_is_fast_and_teaches_nothing() {
    let (f, voices) = rematch_review_fixture().await;
    let candidate = first_suggestion(open_suggestions(&f).await, "first");
    enqueue_suggestion(
        &f,
        "queue-reject",
        &candidate,
        SuggestionQueueAction::Reject,
        None,
    )
    .await;
    let token = claim_queue(&f, "queue-reject").await;
    let calls = voices.calls.load(Ordering::SeqCst);
    let outcome = queue_rematch_executor(&f, voices.clone())
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "queue-reject".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    let SpeakerDecisionExecution::AppliedWithoutTeaching { correction_id } = outcome else {
        panic!("expected direct rejection");
    };
    assert_eq!(voices.calls.load(Ordering::SeqCst), calls);
    assert_eq!(
        turn_decisions(&f, "first").await,
        vec![("reject".into(), None)]
    );
    assert!(taught_here(&f).await.is_empty());
    assert_eq!(open_turns(&f).await, ["second"]);
    let entry = queue_entry(&f, "queue-reject").await;
    assert_eq!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Applied {
            correction_ids: vec![correction_id],
        })
    );
}
