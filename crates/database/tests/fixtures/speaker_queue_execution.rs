//! One claimed individual named-speaker decision over synthetic audio.
use super::*;
use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use jesinia_application::{
    CapabilityError, LocalModels, ModelInfo, ModelSelection, PersistenceError, PlayAudioInput,
    RecordingDetail,
    audio_locations::{AudioFileIdentity, AudioFileIdentityReader, AudioFileWitness},
    processing::{EmbeddingOutput, EmbeddingRequest, RunWrites, VoiceEmbeddings},
    recording_work::{RecordingWorkOwnership, RecordingWorkQueries},
    speakers::*,
};
use jesinia_domain::recognition::embedding_identity;
use jesinia_infrastructure::audio::LocalAudioIdentity;
use jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, broadcast};

const WAIT: Duration = Duration::from_secs(10);
const SELECTED_VOICE_MODEL: &str = "speakrs-community-1-cpu";

#[derive(Default)]
struct Models {
    embedding: Mutex<String>,
    revision: Mutex<String>,
}

impl Models {
    fn new() -> Self {
        Self {
            embedding: Mutex::new(SELECTED_VOICE_MODEL.into()),
            revision: Mutex::new("1".into()),
        }
    }
}

#[async_trait::async_trait]
impl LocalModels for Models {
    async fn selection(&self) -> Result<ModelSelection, CapabilityError> {
        Ok(ModelSelection {
            embedding: self.embedding.lock().unwrap().clone(),
            ..Default::default()
        })
    }
    async fn list(&self) -> Result<Vec<ModelInfo>, CapabilityError> {
        Ok(vec![])
    }
    async fn select(&self, _: &str) -> Result<(), CapabilityError> {
        Ok(())
    }
    async fn select_embedding(&self, _: &str) -> Result<(), CapabilityError> {
        Ok(())
    }
    async fn install(&self, id: &str) -> Result<ModelInfo, CapabilityError> {
        self.readiness(id).await
    }
    async fn verify(&self, id: &str) -> Result<ModelInfo, CapabilityError> {
        self.readiness(id).await
    }
    async fn readiness(&self, id: &str) -> Result<ModelInfo, CapabilityError> {
        Ok(ModelInfo {
            experimental_word_timestamps: false,
            id: id.into(),
            category: "embedding".into(),
            revision: self.revision.lock().unwrap().clone(),
            installed: true,
            verified: true,
            bytes: None,
            license: "synthetic".into(),
            path: None,
            detail: json!({"provides_voice_embeddings": true}),
        })
    }
    async fn remove(&self, _: &str) -> Result<(), CapabilityError> {
        Ok(())
    }
}

#[derive(Default)]
struct Embeddings {
    hold: AtomicBool,
    fail: AtomicBool,
    pause_on_call: AtomicUsize,
    fail_on_call: AtomicUsize,
    calls: AtomicUsize,
    entered: Notify,
    resume: Notify,
    output_model: Mutex<Option<String>>,
    output_revision: Mutex<Option<String>>,
}

#[async_trait::async_trait]
impl VoiceEmbeddings for Embeddings {
    async fn embed(&self, request: &EmbeddingRequest) -> Result<EmbeddingOutput, CapabilityError> {
        assert!(
            request.yields_to_dictation,
            "queued voice work must yield to dictation"
        );
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.hold.swap(false, Ordering::SeqCst)
            || self.pause_on_call.load(Ordering::SeqCst) == call
        {
            if self.pause_on_call.load(Ordering::SeqCst) == call {
                self.pause_on_call.store(0, Ordering::SeqCst);
            }
            self.entered.notify_one();
            self.resume.notified().await;
        }
        if self.fail_on_call.load(Ordering::SeqCst) == call {
            self.fail_on_call.store(0, Ordering::SeqCst);
            return Err(CapabilityError::message("fixture embedding failure"));
        }
        if self.fail.swap(false, Ordering::SeqCst) {
            return Err(CapabilityError::message("fixture embedding failure"));
        }
        let (space, revision) = embedding_identity(&request.model, "1")
            .ok_or_else(|| CapabilityError::message("unsupported fixture embedding model"))?;
        let model = self
            .output_model
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| space.into());
        let revision = self
            .output_revision
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(revision);
        Ok(EmbeddingOutput {
            model,
            revision,
            vector: vec![1.0, 0.0],
            metrics: json!({"mock": true}),
        })
    }
}

struct SpeakerEmbeddings;

#[async_trait::async_trait]
impl VoiceEmbeddings for SpeakerEmbeddings {
    async fn embed(&self, request: &EmbeddingRequest) -> Result<EmbeddingOutput, CapabilityError> {
        let (space, revision) = embedding_identity(&request.model, "1")
            .ok_or_else(|| CapabilityError::message("unsupported fixture embedding model"))?;
        Ok(EmbeddingOutput {
            model: space.into(),
            revision,
            vector: vec![1.0, 0.0],
            metrics: json!({"mock": true}),
        })
    }
}

#[derive(Default)]
struct WitnessControl {
    pause_on_unchanged: AtomicUsize,
    unchanged_calls: AtomicUsize,
    unchanged_entered: Notify,
    unchanged_resume: Notify,
}

#[derive(Default)]
struct ObservedReader {
    inner: LocalAudioIdentity,
    identify_calls: AtomicUsize,
    pause_on_identify: AtomicUsize,
    identify_entered: Notify,
    identify_resume: Notify,
    control: Arc<WitnessControl>,
}

struct ObservedWitness {
    inner: Box<dyn AudioFileWitness>,
    control: Arc<WitnessControl>,
}

#[async_trait::async_trait]
impl AudioFileIdentityReader for ObservedReader {
    async fn identify(&self, path: &Path) -> Result<AudioFileIdentity, CapabilityError> {
        let call = self.identify_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.pause_on_identify.load(Ordering::SeqCst) == call {
            self.pause_on_identify.store(0, Ordering::SeqCst);
            self.identify_entered.notify_one();
            self.identify_resume.notified().await;
        }
        self.inner.identify(path).await
    }

    async fn witness(&self, path: &Path) -> Result<Box<dyn AudioFileWitness>, CapabilityError> {
        Ok(Box::new(ObservedWitness {
            inner: self.inner.witness(path).await?,
            control: self.control.clone(),
        }))
    }
}

#[async_trait::async_trait]
impl AudioFileWitness for ObservedWitness {
    async fn unchanged(&self) -> Result<bool, CapabilityError> {
        let call = self.control.unchanged_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.control.pause_on_unchanged.load(Ordering::SeqCst) == call {
            self.control.pause_on_unchanged.store(0, Ordering::SeqCst);
            self.control.unchanged_entered.notify_one();
            self.control.unchanged_resume.notified().await;
        }
        self.inner.unchanged().await
    }
}

struct Scene {
    _tmp: tempfile::TempDir,
    path: std::path::PathBuf,
    audio: std::path::PathBuf,
    store: Arc<SqliteStore>,
    executor: Arc<SpeakerDecisionExecutor<SqliteStore>>,
    speakers: SpeakerService,
    embeddings: Arc<Embeddings>,
    models: Arc<Models>,
    reader: Arc<ObservedReader>,
}

fn scene_bundle(tmp: &tempfile::TempDir) -> ImportBundle {
    let mut fixture = bundle();
    let audio = tmp.path().join("synthetic.owned.audio");
    std::fs::write(&audio, b"synthetic owned audio").unwrap();
    fixture.tracks[0].available = true;
    fixture.tracks[0].path = audio.to_string_lossy().into_owned();
    fixture.tracks[0].duration_ms = Some(60_000);
    fixture.recording.duration_ms = Some(60_000);
    let template = fixture.segments[0].clone();
    fixture.segments = vec![
        TranscriptSegment {
            id: "first".into(),
            track_id: Some("track".into()),
            ordinal: 0,
            start_ms: Some(4_000),
            end_ms: Some(8_400),
            ..template.clone()
        },
        TranscriptSegment {
            id: "second".into(),
            track_id: Some("track".into()),
            ordinal: 1,
            start_ms: Some(10_000),
            end_ms: Some(14_400),
            ..template
        },
    ];
    fixture
}

fn group_bundle(tmp: &tempfile::TempDir) -> ImportBundle {
    let mut fixture = bundle();
    let audio = tmp.path().join("synthetic.group.audio");
    std::fs::write(&audio, b"synthetic owned audio").unwrap();
    fixture.tracks[0].available = true;
    fixture.tracks[0].path = audio.to_string_lossy().into_owned();
    fixture.tracks[0].duration_ms = Some(60_000);
    fixture.recording.duration_ms = Some(60_000);
    let template = fixture.segments[0].clone();
    fixture.segments = vec![
        TranscriptSegment {
            id: "long".into(),
            track_id: Some("track".into()),
            ordinal: 0,
            start_ms: Some(4_000),
            end_ms: Some(8_400),
            ..template.clone()
        },
        TranscriptSegment {
            id: "short-a".into(),
            track_id: Some("track".into()),
            ordinal: 1,
            start_ms: Some(9_800),
            end_ms: Some(11_800),
            ..template.clone()
        },
        TranscriptSegment {
            id: "short-b".into(),
            track_id: Some("track".into()),
            ordinal: 2,
            start_ms: Some(12_200),
            end_ms: Some(14_200),
            ..template
        },
    ];
    fixture
}

async fn build_scene(tmp: tempfile::TempDir, store: SqliteStore, fixture: ImportBundle) -> Scene {
    let path = tmp.path().join("test.db");
    let audio = std::path::PathBuf::from(&fixture.tracks[0].path);
    let store = Arc::new(store);
    store.import(&fixture).await.unwrap();
    for (id, name) in [("person", "Person"), ("other", "Other")] {
        store
            .create_profile(&SpeakerProfile {
                id: id.into(),
                name: name.into(),
                created_at: "2026-01-01T00:00:00Z".into(),
            })
            .await
            .unwrap();
    }
    let embeddings = Arc::new(Embeddings::default());
    let models = Arc::new(Models::new());
    let reader = Arc::new(ObservedReader::default());
    let ownership: Arc<dyn RecordingWorkOwnership> =
        Arc::new(LocalRecordingWorkOwnership::new(&path));
    let files: Arc<dyn AudioFileIdentityReader> = reader.clone();
    let executor = Arc::new(SpeakerDecisionExecutor::new(
        store.clone(),
        store.clone(),
        store.clone(),
        embeddings.clone(),
        models.clone(),
        files.clone(),
        ownership.clone(),
    ));
    let speakers = SpeakerService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        Arc::new(SpeakerEmbeddings),
        models.clone(),
        store.clone(),
        ownership,
        files,
    );
    Scene {
        _tmp: tmp,
        path,
        audio,
        store,
        executor,
        speakers,
        embeddings,
        models,
        reader,
    }
}

async fn scene() -> Scene {
    let (tmp, store) = database().await;
    let fixture = scene_bundle(&tmp);
    build_scene(tmp, store, fixture).await
}

async fn publish_group_detection(scene: &Scene) {
    let mut run = ProcessingRun {
        id: "speakers-track".into(),
        recording_id: "r".into(),
        kind: "diarization".into(),
        model: "synthetic".into(),
        model_revision: "1".into(),
        status: "running".into(),
        started_at: "2026-01-01T00:00:00Z".into(),
        completed_at: None,
        configuration: json!({"track":{"id":"track"},"request":{}}),
        result: json!({}),
        error: None,
    };
    scene.store.start(&run).await.unwrap();
    run.status = "completed".into();
    run.completed_at = Some("2026-01-01T00:00:00Z".into());
    run.result = json!({
        "intervals": [SpeakerInterval {
            start_ms: 2_800,
            end_ms: 20_000,
            speaker: "anonymous-0".into(),
            track_id: Some("track".into()),
        }]
    });
    scene.store.finish(&run, &[]).await.unwrap();
}

async fn group_scene() -> Scene {
    let (tmp, store) = database().await;
    let fixture = group_bundle(&tmp);
    let scene = build_scene(tmp, store, fixture).await;
    publish_group_detection(&scene).await;
    scene
}

fn walk_away_bundle(tmp: &tempfile::TempDir) -> ImportBundle {
    let mut fixture = bundle();
    let audio = tmp.path().join("synthetic.walkaway.audio");
    std::fs::write(&audio, b"synthetic owned audio").unwrap();
    fixture.tracks[0].available = true;
    fixture.tracks[0].path = audio.to_string_lossy().into_owned();
    fixture.tracks[0].duration_ms = Some(300_000);
    fixture.recording.duration_ms = Some(300_000);
    let template = fixture.segments[0].clone();
    fixture.segments = (0..50)
        .map(|i| {
            let local_start = 4_000 + i as i64 * 5_000;
            TranscriptSegment {
                id: format!("turn-{i:02}"),
                track_id: Some("track".into()),
                ordinal: i,
                start_ms: Some(local_start + 2_800),
                end_ms: Some(local_start + 4_000 + 2_800),
                ..template.clone()
            }
        })
        .collect();
    fixture
}

async fn walk_away_scene() -> Scene {
    let (tmp, store) = database().await;
    let fixture = walk_away_bundle(&tmp);
    build_scene(tmp, store, fixture).await
}

async fn enqueue(scene: &Scene, id: &str, segment: &str, profile: &str) {
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let item = EnqueueSpeakerDecision::from_individual(
        id.into(),
        "r".into(),
        segment.into(),
        profile.into(),
        &detail,
        "2026-01-01T00:00:00Z".into(),
    )
    .unwrap();
    assert!(matches!(
        scene.store.enqueue_speaker_decision(&item).await.unwrap(),
        EnqueueSpeakerDecisionOutcome::Enqueued(_)
    ));
}

async fn claim(scene: &Scene, id: &str) -> String {
    let entry = scene
        .store
        .claim_next_speaker_decision("worker", "2026-01-01T00:00:00Z", "2026-01-01T00:01:00Z")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.id, id);
    entry.claim.unwrap().token
}

fn spawn_execute(
    scene: &Scene,
    id: &str,
    token: &str,
) -> tokio::task::JoinHandle<Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError>> {
    let executor = scene.executor.clone();
    let input = ExecuteSpeakerDecisionInput {
        decision_id: id.into(),
        claim_token: token.into(),
    };
    tokio::spawn(async move { executor.execute_claimed_individual(input).await })
}

async fn wait_entered(scene: &Scene) {
    tokio::time::timeout(WAIT, scene.embeddings.entered.notified())
        .await
        .unwrap();
}

async fn query_count(scene: &Scene, sql: &str, bind: &str) -> i64 {
    let pool = open_existing(&scene.path).await.unwrap();
    let count = sqlx::query_scalar::<_, i64>(sql)
        .bind(bind)
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    count
}

async fn assert_no_applied_evidence(scene: &Scene, segment: &str) {
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert!(
        !detail
            .corrections
            .iter()
            .any(|correction| correction.segment_id == segment
                && correction.action == "assign"
                && correction.profile_id.as_deref() == Some("person"))
    );
    assert!(
        scene
            .store
            .examples(Some("person"))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        query_count(
            scene,
            "SELECT COUNT(*) FROM voice_example_sources WHERE segment_id = ?1",
            segment
        )
        .await,
        0
    );
}

async fn enqueue_group(scene: &Scene, id: &str, profile: &str, segments: &[&str]) {
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let segment_ids: Vec<String> = segments.iter().map(|id| (*id).into()).collect();
    let evidence = SpeakerDecisionEvidence::review(&detail, &segment_ids).unwrap();
    let item = EnqueueSpeakerDecision {
        id: id.into(),
        recording_id: "r".into(),
        decision: SpeakerDecisionKind::SelectedGroup {
            profile_id: profile.into(),
            segment_ids,
        },
        evidence,
        enqueued_at: "2026-01-01T00:00:00Z".into(),
    };
    assert!(matches!(
        scene.store.enqueue_speaker_decision(&item).await.unwrap(),
        EnqueueSpeakerDecisionOutcome::Enqueued(_)
    ));
}

async fn group_links(scene: &Scene) -> Vec<(String, String, String)> {
    let pool = open_existing(&scene.path).await.unwrap();
    let links = sqlx::query_as::<_, (String, String, String)>(
        "SELECT example_id, segment_id, decision_id
         FROM voice_example_sources ORDER BY segment_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    pool.close().await;
    links
}

async fn assert_group_not_applied(scene: &Scene, segments: &[&str]) {
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    for segment in segments {
        assert!(!detail.corrections.iter().any(|correction| {
            correction.segment_id == *segment
                && correction.action == "assign"
                && correction.profile_id.as_deref() == Some("person")
        }));
        assert_eq!(
            query_count(
                scene,
                "SELECT COUNT(*) FROM voice_example_sources WHERE segment_id = ?1",
                segment
            )
            .await,
            0
        );
    }
    assert!(
        scene
            .store
            .examples(Some("person"))
            .await
            .unwrap()
            .is_empty()
    );
}

async fn individual_item(
    scene: &Scene,
    id: &str,
    segment: &str,
    profile: &str,
) -> EnqueueSpeakerDecision {
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    EnqueueSpeakerDecision::from_individual(
        id.into(),
        "r".into(),
        segment.into(),
        profile.into(),
        &detail,
        "2026-01-01T00:00:00Z".into(),
    )
    .unwrap()
}

async fn unknown_item(scene: &Scene, id: &str, segment: &str) -> EnqueueSpeakerDecision {
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    EnqueueSpeakerDecision {
        id: id.into(),
        recording_id: "r".into(),
        decision: SpeakerDecisionKind::Individual {
            segment_id: segment.into(),
            profile_id: None,
        },
        evidence: SpeakerDecisionEvidence::review(&detail, &[segment.into()]).unwrap(),
        enqueued_at: "2026-01-01T00:00:00Z".into(),
    }
}

fn queue_runner(
    scene: &Scene,
    config: SpeakerDecisionQueueRunnerConfig,
) -> SpeakerDecisionQueueRunner<SqliteStore> {
    SpeakerDecisionQueueRunner::new(scene.store.clone(), scene.executor.clone(), config).unwrap()
}

async fn wait_for_runner_event(
    receiver: &mut broadcast::Receiver<SpeakerDecisionQueueRunnerEvent>,
    matches: impl Fn(&SpeakerDecisionQueueRunnerEvent) -> bool,
) -> SpeakerDecisionQueueRunnerEvent {
    tokio::time::timeout(WAIT, async {
        loop {
            match receiver.recv().await {
                Ok(event) if matches(&event) => return event,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("queue runner event stream closed")
                }
            }
        }
    })
    .await
    .expect("queue runner event timed out")
}

fn runner_stamp(time: chrono::DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

async fn mixed_extra_items(scene: &Scene, prefix: &str) -> Vec<EnqueueSpeakerDecision> {
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let segments = ["long", "short-a", "short-b"];
    let mut items = Vec::new();
    for segment in segments {
        for (label, profile) in [
            ("unknown", None),
            ("person", Some("person")),
            ("other", Some("other")),
        ] {
            if segment == "long" && profile == Some("person") {
                continue;
            }
            let segment_id = segment.to_owned();
            items.push(EnqueueSpeakerDecision {
                id: format!("{prefix}-ind-{segment}-{label}"),
                recording_id: "r".into(),
                decision: SpeakerDecisionKind::Individual {
                    segment_id: segment_id.clone(),
                    profile_id: profile.map(str::to_owned),
                },
                evidence: SpeakerDecisionEvidence::review(&detail, &[segment_id]).unwrap(),
                enqueued_at: "2026-01-01T00:00:00Z".into(),
            });
        }
    }
    for profile in ["person", "other"] {
        for mask in 1_u8..8 {
            let segment_ids: Vec<String> = segments
                .iter()
                .enumerate()
                .filter(|(index, _)| mask & (1 << index) != 0)
                .map(|(_, segment)| (*segment).to_owned())
                .collect();
            items.push(EnqueueSpeakerDecision {
                id: format!("{prefix}-group-{profile}-{mask}"),
                recording_id: "r".into(),
                decision: SpeakerDecisionKind::SelectedGroup {
                    profile_id: profile.into(),
                    segment_ids: segment_ids.clone(),
                },
                evidence: SpeakerDecisionEvidence::review(&detail, &segment_ids).unwrap(),
                enqueued_at: "2026-01-01T00:00:00Z".into(),
            });
        }
    }
    let mut suggestion = 0_u8;
    while items.len() < 49 {
        let segment = segments[usize::from(suggestion) % segments.len()].to_owned();
        let action = match suggestion % 3 {
            0 => SuggestionQueueAction::Accept,
            1 => SuggestionQueueAction::Replace,
            _ => SuggestionQueueAction::Reject,
        };
        let replacement_profile_id =
            matches!(action, SuggestionQueueAction::Replace).then(|| "other".to_owned());
        let candidate = QueuedRematchCandidate {
            pass_id: format!("{prefix}-pass-{suggestion}"),
            segment_id: segment.clone(),
            proposed_profile_id: "person".into(),
            evidence: RematchEvidence {
                id: format!("{prefix}-evidence-{suggestion}"),
                recording_id: "r".into(),
                track_id: "track".into(),
                start_ms: 1_200,
                end_ms: 5_600,
                source_sha256: "synthetic-source".into(),
                transcription_run_id: "import:r".into(),
                speaker_run_id: "speakers-track".into(),
                model: "wespeaker-voxceleb-resnet34".into(),
                revision: "1:speakrs-0.7.0:masked-window-v1:cpu".into(),
                reference_fingerprint: "synthetic-references".into(),
            },
            interval: PlayAudioInput {
                recording_id: "r".into(),
                track_id: "track".into(),
                start_ms: 1_200,
                duration_ms: 4_400,
            },
            decisions: 0,
        };
        items.push(EnqueueSpeakerDecision {
            id: format!("{prefix}-suggestion-{suggestion}"),
            recording_id: "r".into(),
            decision: SpeakerDecisionKind::Suggestion {
                candidate: Box::new(candidate),
                action,
                replacement_profile_id,
            },
            evidence: SpeakerDecisionEvidence::review(&detail, &[segment]).unwrap(),
            enqueued_at: "2026-01-01T00:00:00Z".into(),
        });
        suggestion += 1;
    }
    assert_eq!(items.len(), 49);
    items
}

struct RenewalProbe {
    correction_entered: Notify,
    correction_resume: Notify,
    renew_entered: Notify,
    hold_correction: AtomicBool,
    correction_held: AtomicBool,
}

impl RenewalProbe {
    fn new() -> Self {
        Self {
            correction_entered: Notify::new(),
            correction_resume: Notify::new(),
            renew_entered: Notify::new(),
            hold_correction: AtomicBool::new(true),
            correction_held: AtomicBool::new(false),
        }
    }
}

struct RenewalStore {
    store: Arc<SqliteStore>,
    probe: Arc<RenewalProbe>,
}

type RenewalUnit = <SqliteStore as EnrollmentTransactions>::Unit;

#[async_trait::async_trait]
impl EnrollmentTransactions for RenewalStore {
    type Unit = RenewalUnit;

    async fn begin_enrollment(&self) -> Result<RenewalUnit, PersistenceError> {
        self.store.begin_enrollment().await
    }
}

#[async_trait::async_trait]
impl RecordingWorkQueries for RenewalStore {
    async fn recording_work_blocked(&self, id: &str) -> Result<bool, PersistenceError> {
        self.store.recording_work_blocked(id).await
    }
}

#[async_trait::async_trait]
impl RecordingEnrollmentStore<RenewalUnit> for RenewalStore {
    async fn enrollment_track(
        &self,
        recording_id: &str,
        track_id: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError> {
        self.store.enrollment_track(recording_id, track_id).await
    }

    async fn held_track(
        &self,
        unit: &mut RenewalUnit,
        recording_id: &str,
        track_id: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError> {
        self.store.held_track(unit, recording_id, track_id).await
    }

    async fn held_detail(
        &self,
        unit: &mut RenewalUnit,
        recording_id: &str,
    ) -> Result<Option<RecordingDetail>, PersistenceError> {
        self.store.held_detail(unit, recording_id).await
    }

    async fn held_labeled_segments(
        &self,
        unit: &mut RenewalUnit,
        recording_id: &str,
    ) -> Result<Vec<TranscriptSegment>, PersistenceError> {
        self.store.held_labeled_segments(unit, recording_id).await
    }

    async fn held_examples(
        &self,
        unit: &mut RenewalUnit,
    ) -> Result<Vec<VoiceExample>, PersistenceError> {
        self.store.held_examples(unit).await
    }

    async fn held_examples_for_profile(
        &self,
        unit: &mut RenewalUnit,
        profile_id: &str,
    ) -> Result<Vec<VoiceExample>, PersistenceError> {
        self.store.held_examples_for_profile(unit, profile_id).await
    }

    async fn held_example_audio_links(
        &self,
        unit: &mut RenewalUnit,
        recording_id: &str,
    ) -> Result<Vec<ExampleAudioLink>, PersistenceError> {
        self.store
            .held_example_audio_links(unit, recording_id)
            .await
    }

    async fn held_example_sources(
        &self,
        unit: &mut RenewalUnit,
        id: &str,
    ) -> Result<Option<Vec<ExampleSource>>, PersistenceError> {
        self.store.held_example_sources(unit, id).await
    }

    async fn insert_recording_example(
        &self,
        unit: &mut RenewalUnit,
        example: &VoiceExample,
        sources: &[ExampleSource],
    ) -> Result<RecordedExample, PersistenceError> {
        self.store
            .insert_recording_example(unit, example, sources)
            .await
    }
}

#[async_trait::async_trait]
impl ReviewedCorrectionStore<RenewalUnit> for RenewalStore {
    async fn held_profiles(
        &self,
        unit: &mut RenewalUnit,
    ) -> Result<Vec<SpeakerProfile>, PersistenceError> {
        self.store.held_profiles(unit).await
    }

    async fn insert_held_correction(
        &self,
        unit: &mut RenewalUnit,
        correction: &Correction,
        expected_revision: usize,
        attributed: Option<&str>,
    ) -> Result<bool, PersistenceError> {
        if self.probe.hold_correction.swap(false, Ordering::SeqCst) {
            self.probe.correction_held.store(true, Ordering::SeqCst);
            self.probe.correction_entered.notify_one();
            self.probe.correction_resume.notified().await;
            self.probe.correction_held.store(false, Ordering::SeqCst);
        }
        self.store
            .insert_held_correction(unit, correction, expected_revision, attributed)
            .await
    }
}

#[async_trait::async_trait]
impl SpeakerDecisionQueueStore<RenewalUnit> for RenewalStore {
    async fn held_speaker_decision_entry(
        &self,
        unit: &mut RenewalUnit,
        id: &str,
    ) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError> {
        self.store.held_speaker_decision_entry(unit, id).await
    }

    async fn preflight_speaker_decision(
        &self,
        unit: &mut RenewalUnit,
        id: &str,
        claim_token: &str,
    ) -> Result<SpeakerDecisionPreflight, PersistenceError> {
        self.store
            .preflight_speaker_decision(unit, id, claim_token)
            .await
    }

    async fn complete_speaker_decision(
        &self,
        unit: &mut RenewalUnit,
        completion: &CompleteSpeakerDecisionInput,
    ) -> Result<CompleteSpeakerDecisionOutcome, PersistenceError> {
        self.store.complete_speaker_decision(unit, completion).await
    }
}

#[async_trait::async_trait]
impl SpeakerDecisionQueueQueries for RenewalStore {
    async fn speaker_decision_entry(
        &self,
        id: &str,
    ) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError> {
        self.store.speaker_decision_entry(id).await
    }

    async fn speaker_decision_queue(
        &self,
        recording_id: &str,
    ) -> Result<Vec<SpeakerDecisionQueueEntry>, PersistenceError> {
        self.store.speaker_decision_queue(recording_id).await
    }

    async fn speaker_decision_claim_state(
        &self,
        id: &str,
    ) -> Result<Option<SpeakerDecisionClaimState>, PersistenceError> {
        self.store.speaker_decision_claim_state(id).await
    }

    async fn speaker_decision_next_claim_expiry(&self) -> Result<Option<String>, PersistenceError> {
        self.store.speaker_decision_next_claim_expiry().await
    }

    async fn speaker_decision_queue_has_pending(&self) -> Result<bool, PersistenceError> {
        self.store.speaker_decision_queue_has_pending().await
    }
}

#[async_trait::async_trait]
impl SpeakerDecisionQueueWrites for RenewalStore {
    async fn enqueue_speaker_decision(
        &self,
        item: &EnqueueSpeakerDecision,
    ) -> Result<EnqueueSpeakerDecisionOutcome, PersistenceError> {
        self.store.enqueue_speaker_decision(item).await
    }

    async fn claim_next_speaker_decision(
        &self,
        owner: &str,
        claimed_at: &str,
        expires_at: &str,
    ) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError> {
        self.store
            .claim_next_speaker_decision(owner, claimed_at, expires_at)
            .await
    }

    async fn recover_claimed_speaker_decisions(
        &self,
        now: &str,
    ) -> Result<usize, PersistenceError> {
        self.store.recover_claimed_speaker_decisions(now).await
    }

    async fn renew_speaker_decision_claim(
        &self,
        id: &str,
        claim_token: &str,
        expires_at: &str,
    ) -> Result<bool, PersistenceError> {
        if self.probe.correction_held.load(Ordering::SeqCst) {
            self.probe.renew_entered.notify_one();
        }
        self.store
            .renew_speaker_decision_claim(id, claim_token, expires_at)
            .await
    }

    async fn cancel_speaker_decision(
        &self,
        id: &str,
        cancelled_at: &str,
    ) -> Result<CancelSpeakerDecisionOutcome, PersistenceError> {
        self.store.cancel_speaker_decision(id, cancelled_at).await
    }

    async fn settle_speaker_decision(
        &self,
        settlement: &SettleSpeakerDecisionInput,
    ) -> Result<SettleSpeakerDecisionOutcome, PersistenceError> {
        self.store.settle_speaker_decision(settlement).await
    }
}

#[async_trait::async_trait]
impl RematchHistoryQueries for RenewalStore {
    async fn rematch_pass(&self, id: &str) -> Result<Option<SavedRematchPass>, PersistenceError> {
        self.store.rematch_pass(id).await
    }

    async fn latest_rematch_passes(
        &self,
        recording_id: &str,
    ) -> Result<Vec<SavedRematchPass>, PersistenceError> {
        self.store.latest_rematch_passes(recording_id).await
    }
}

#[async_trait::async_trait]
impl RematchHistoryStore<RenewalUnit> for RenewalStore {
    async fn held_rematch_pass(
        &self,
        unit: &mut RenewalUnit,
        id: &str,
    ) -> Result<Option<SavedRematchPass>, PersistenceError> {
        self.store.held_rematch_pass(unit, id).await
    }

    async fn held_latest_rematch_pass(
        &self,
        unit: &mut RenewalUnit,
        recording_id: &str,
    ) -> Result<Option<SavedRematchPass>, PersistenceError> {
        self.store
            .held_latest_rematch_pass(unit, recording_id)
            .await
    }

    async fn held_recording_suggestions(
        &self,
        unit: &mut RenewalUnit,
        recording_id: &str,
    ) -> Result<Vec<SpeakerSuggestion>, PersistenceError> {
        self.store
            .held_recording_suggestions(unit, recording_id)
            .await
    }

    async fn insert_rematch_pass(
        &self,
        unit: &mut RenewalUnit,
        pass: &SavedRematchPass,
    ) -> Result<(), PersistenceError> {
        self.store.insert_rematch_pass(unit, pass).await
    }

    async fn held_segment(
        &self,
        unit: &mut RenewalUnit,
        id: &str,
    ) -> Result<Option<TranscriptSegment>, PersistenceError> {
        self.store.held_segment(unit, id).await
    }
}

#[tokio::test]
async fn runner_renewal_waits_for_same_held_writer_without_blocking_execution() {
    let (tmp, store) = database().await;
    let fixture = scene_bundle(&tmp);
    let real_store = Arc::new(store);
    real_store.import(&fixture).await.unwrap();
    for (id, name) in [("person", "Person"), ("other", "Other")] {
        real_store
            .create_profile(&SpeakerProfile {
                id: id.into(),
                name: name.into(),
                created_at: "2026-01-01T00:00:00Z".into(),
            })
            .await
            .unwrap();
    }
    let embeddings = Arc::new(Embeddings::default());
    let models = Arc::new(Models::new());
    let reader = Arc::new(ObservedReader::default());
    let ownership: Arc<dyn RecordingWorkOwnership> = Arc::new(LocalRecordingWorkOwnership::new(
        &tmp.path().join("test.db"),
    ));
    let probe = Arc::new(RenewalProbe::new());
    let store = Arc::new(RenewalStore {
        store: real_store.clone(),
        probe: probe.clone(),
    });
    let files: Arc<dyn AudioFileIdentityReader> = reader;
    let executor = Arc::new(SpeakerDecisionExecutor::new(
        store.clone(),
        real_store.clone(),
        real_store.clone(),
        embeddings.clone(),
        models.clone(),
        files,
        ownership,
    ));
    let mut config = SpeakerDecisionQueueRunnerConfig::new("runner-held-writer");
    config.claim_duration = Duration::from_millis(600);
    config.renew_every = Duration::from_millis(100);
    let runner = SpeakerDecisionQueueRunner::new(store, executor, config).unwrap();
    let mut events = runner.subscribe();
    runner.start().unwrap();
    let detail = real_store.detail("r").await.unwrap().unwrap();
    let item = EnqueueSpeakerDecision::from_individual(
        "held-writer".into(),
        "r".into(),
        "first".into(),
        "person".into(),
        &detail,
        "2026-01-01T00:00:00Z".into(),
    )
    .unwrap();
    runner.enqueue(&item).await.unwrap();
    tokio::time::timeout(WAIT, probe.correction_entered.notified())
        .await
        .unwrap();
    tokio::time::timeout(WAIT, probe.renew_entered.notified())
        .await
        .unwrap();
    probe.correction_resume.notify_one();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match events.recv().await {
                Ok(SpeakerDecisionQueueRunnerEvent::Settled {
                    decision_id,
                    outcome: SpeakerDecisionExecution::Applied { .. },
                    ..
                }) if decision_id == "held-writer" => break,
                Ok(SpeakerDecisionQueueRunnerEvent::Error { message }) => {
                    panic!("renewal hit writer contention error: {message}")
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => panic!("runner events closed"),
            }
        }
    })
    .await
    .expect("execution must advance while renewal waits on its held writer");
    runner.shutdown().await.unwrap();
    let detail = real_store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.corrections.len(), 1);
    assert_eq!(detail.corrections[0].segment_id, "first");
    assert_eq!(detail.corrections[0].action, "assign");
    assert_eq!(real_store.examples(Some("person")).await.unwrap().len(), 1);
}

#[tokio::test]
async fn runner_walks_away_through_50_distinct_turns_for_two_people() {
    let scene = walk_away_scene().await;
    let runner = queue_runner(
        &scene,
        SpeakerDecisionQueueRunnerConfig::new("runner-walk-away"),
    );
    scene.embeddings.pause_on_call.store(1, Ordering::SeqCst);
    runner.start().unwrap();
    let first = individual_item(&scene, "walk-00", "turn-00", "person").await;
    runner.enqueue(&first).await.unwrap();
    wait_entered(&scene).await;

    let mut extras = Vec::new();
    for i in 1..50 {
        let profile = if i % 2 == 0 { "person" } else { "other" };
        extras.push(
            individual_item(
                &scene,
                &format!("walk-{i:02}"),
                &format!("turn-{i:02}"),
                profile,
            )
            .await,
        );
    }
    tokio::time::timeout(WAIT, async {
        for item in &extras {
            assert!(matches!(
                runner.enqueue(item).await.unwrap(),
                EnqueueSpeakerDecisionOutcome::Enqueued(_)
            ));
        }
    })
    .await
    .expect("enqueues must not wait for held extraction");
    let queue = scene.store.speaker_decision_queue("r").await.unwrap();
    assert_eq!(queue.len(), 50);
    assert_eq!(
        queue
            .iter()
            .filter(|entry| entry.status == SpeakerDecisionQueueStatus::Claimed)
            .count(),
        1
    );
    assert_eq!(
        queue
            .iter()
            .filter(|entry| entry.status == SpeakerDecisionQueueStatus::Queued)
            .count(),
        49
    );
    scene.embeddings.resume.notify_one();
    tokio::time::timeout(WAIT, async {
        loop {
            let queue = scene.store.speaker_decision_queue("r").await.unwrap();
            if queue
                .iter()
                .all(|entry| entry.status == SpeakerDecisionQueueStatus::Settled)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("all 50 decisions must complete unattended");
    runner.shutdown().await.unwrap();

    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.corrections.len(), 50);
    for i in 0..50 {
        let segment = format!("turn-{i:02}");
        let expected = if i % 2 == 0 { "person" } else { "other" };
        let corrections: Vec<_> = detail
            .corrections
            .iter()
            .filter(|correction| correction.segment_id == segment)
            .collect();
        assert_eq!(corrections.len(), 1, "{segment} has one correction");
        assert_eq!(corrections[0].action, "assign");
        assert_eq!(corrections[0].profile_id.as_deref(), Some(expected));
    }
    let examples = scene.store.examples(None).await.unwrap();
    assert_eq!(examples.len(), 50);
    assert_eq!(
        examples
            .iter()
            .filter(|example| example.profile_id == "person")
            .count(),
        25
    );
    assert_eq!(
        examples
            .iter()
            .filter(|example| example.profile_id == "other")
            .count(),
        25
    );
    let links = group_links(&scene).await;
    assert_eq!(links.len(), 50);
    let unique_examples: std::collections::BTreeSet<_> = links
        .iter()
        .map(|(example, _, _)| example.as_str())
        .collect();
    assert_eq!(unique_examples.len(), 50);

    let reopened = SqliteStore::new(open_existing(&scene.path).await.unwrap());
    let queue = reopened.speaker_decision_queue("r").await.unwrap();
    assert_eq!(queue.len(), 50);
    let ids: std::collections::BTreeSet<_> = queue.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(ids.len(), 50);
    let reopened_detail = reopened.detail("r").await.unwrap().unwrap();
    assert_eq!(reopened_detail.corrections.len(), 50);
    assert_eq!(reopened.examples(None).await.unwrap().len(), 50);
    for i in 0..50 {
        let segment = format!("turn-{i:02}");
        let correction_id = reopened_detail
            .corrections
            .iter()
            .find(|correction| correction.segment_id == segment)
            .unwrap()
            .id
            .clone();
        let entry = queue
            .iter()
            .find(|entry| entry.id == format!("walk-{i:02}"))
            .unwrap();
        assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
        assert_eq!(entry.evidence.targets[0].segment_id, segment);
        assert_eq!(
            entry.outcome,
            Some(SpeakerDecisionOutcome::Applied {
                correction_ids: vec![correction_id],
            })
        );
    }
}

#[tokio::test]
async fn runner_config_rejects_overflowing_claim_duration() {
    let scene = scene().await;
    let mut config = SpeakerDecisionQueueRunnerConfig::new("runner-overflow");
    config.claim_duration = Duration::from_secs(u64::MAX);
    config.renew_every = Duration::from_secs(1);
    assert!(matches!(
        SpeakerDecisionQueueRunner::new(scene.store.clone(), scene.executor.clone(), config),
        Err(SpeakerDecisionQueueRunnerError::InvalidConfig(_))
    ));
}

#[tokio::test]
async fn queued_individual_execution_enqueues_while_paused_and_commits_atomically() {
    let scene = scene().await;
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let task = spawn_execute(&scene, "decision-1", &token_1);
    wait_entered(&scene).await;

    enqueue(&scene, "decision-2", "second", "person").await;
    let second = scene
        .store
        .speaker_decision_entry("decision-2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.status, SpeakerDecisionQueueStatus::Queued);
    assert_eq!(
        scene.store.speaker_decision_queue("r").await.unwrap().len(),
        2
    );

    scene.embeddings.resume.notify_one();
    let outcome = task.await.unwrap().unwrap();
    let SpeakerDecisionExecution::Applied {
        correction_id,
        example,
        already_present,
    } = outcome
    else {
        panic!("expected applied queue decision");
    };
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 1);
    assert!(!already_present);
    assert_eq!(example.profile_id, "person");
    assert_eq!((example.start_ms, example.end_ms), (1_200, 5_600));
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let corrections: Vec<_> = detail
        .corrections
        .iter()
        .filter(|correction| correction.segment_id == "first")
        .collect();
    assert_eq!(corrections.len(), 1);
    assert_eq!(corrections[0].id, correction_id);
    assert_eq!(corrections[0].action, "assign");
    assert_eq!(corrections[0].profile_id.as_deref(), Some("person"));
    assert_eq!(
        query_count(
            &scene,
            "SELECT COUNT(*) FROM voice_example_sources
             WHERE segment_id = 'first' AND decision_id = ?1",
            &correction_id
        )
        .await,
        1
    );
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert_eq!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Applied {
            correction_ids: vec![correction_id],
        })
    );
}

#[tokio::test]
async fn cancel_during_processing_leaves_no_assignment_or_example() {
    let scene = scene().await;
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let task = spawn_execute(&scene, "decision-1", &token_1);
    wait_entered(&scene).await;

    assert!(matches!(
        scene
            .store
            .cancel_speaker_decision("decision-1", "2026-01-01T00:00:01Z")
            .await
            .unwrap(),
        CancelSpeakerDecisionOutcome::Cancelled(_)
    ));
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Cancelled
    ));
    assert_no_applied_evidence(&scene, "first").await;
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Cancelled);
    assert!(entry.outcome.is_none());
}

#[tokio::test]
async fn cancel_during_processing_wins_over_failure_without_outcome_write() {
    let scene = scene().await;
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    scene.embeddings.fail.store(true, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let task = spawn_execute(&scene, "decision-1", &token_1);
    wait_entered(&scene).await;

    assert!(matches!(
        scene
            .store
            .cancel_speaker_decision("decision-1", "2026-01-01T00:00:01Z")
            .await
            .unwrap(),
        CancelSpeakerDecisionOutcome::Cancelled(_)
    ));
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Cancelled
    ));
    assert_no_applied_evidence(&scene, "first").await;
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Cancelled);
    assert!(entry.outcome.is_none());
}

#[tokio::test]
async fn undo_during_processing_leaves_no_assignment_or_example() {
    let scene = scene().await;
    scene
        .speakers
        .correct(CorrectSegmentInput {
            segment_id: "first".into(),
            profile_id: Some("other".into()),
            text: None,
            action: "assign".into(),
        })
        .await
        .unwrap();
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let task = spawn_execute(&scene, "decision-1", &token_1);
    wait_entered(&scene).await;

    scene.speakers.undo("first").await.unwrap();
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Conflict { .. }
    ));
    assert_no_applied_evidence(&scene, "first").await;
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Conflict { .. })
    ));
}

#[tokio::test]
async fn changed_assignment_during_processing_leaves_no_assignment_or_example() {
    let scene = scene().await;
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let task = spawn_execute(&scene, "decision-1", &token_1);
    wait_entered(&scene).await;

    scene
        .speakers
        .correct(CorrectSegmentInput {
            segment_id: "first".into(),
            profile_id: Some("other".into()),
            text: None,
            action: "assign".into(),
        })
        .await
        .unwrap();
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Conflict { .. }
    ));
    assert_no_applied_evidence(&scene, "first").await;
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert!(
        detail
            .corrections
            .iter()
            .all(|correction| correction.profile_id.as_deref() == Some("other"))
    );
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Conflict { .. })
    ));
}

#[tokio::test]
async fn replaced_source_during_processing_leaves_no_assignment_or_example() {
    let scene = scene().await;
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let task = spawn_execute(&scene, "decision-1", &token_1);
    wait_entered(&scene).await;

    std::fs::write(&scene.audio, b"replaced synthetic owned audio").unwrap();
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Conflict { .. }
    ));
    assert_no_applied_evidence(&scene, "first").await;
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Conflict { .. })
    ));
}

#[tokio::test]
async fn changed_voice_evidence_during_processing_skips_and_keeps_independent_example() {
    let scene = scene().await;
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let task = spawn_execute(&scene, "decision-1", &token_1);
    wait_entered(&scene).await;

    let independent = scene
        .speakers
        .enroll(EnrollSpeakerInput {
            profile_id: "other".into(),
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms: 1_200,
            end_ms: 5_600,
            confirmed: true,
        })
        .await
        .unwrap();
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Skipped { .. }
    ));
    assert_no_applied_evidence(&scene, "first").await;
    let other_examples = scene.store.examples(Some("other")).await.unwrap();
    assert_eq!(other_examples.len(), 1);
    assert_eq!(other_examples[0].id, independent.id);
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Skipped { .. })
    ));
}

#[tokio::test]
async fn queued_assignment_retires_other_linked_example_atomically() {
    let scene = scene().await;
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let turn = detail.reviewed_turn("first").unwrap();
    let first = scene
        .speakers
        .assign_and_teach(AssignAndTeachInput {
            turn,
            profile_id: "other".into(),
            confirmed: true,
        })
        .await
        .unwrap();
    assert!(matches!(first.teaching, TeachingOutcome::Saved(_)));
    assert_eq!(scene.store.examples(Some("other")).await.unwrap().len(), 1);

    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let outcome = scene
        .executor
        .execute_claimed_individual(ExecuteSpeakerDecisionInput {
            decision_id: "decision-1".into(),
            claim_token: token_1,
        })
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        SpeakerDecisionExecution::Applied {
            already_present: false,
            ..
        }
    ));
    assert!(
        scene
            .store
            .examples(Some("other"))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(scene.store.examples(Some("person")).await.unwrap().len(), 1);
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Applied { .. })
    ));
}

#[tokio::test]
async fn independent_example_for_same_person_stays_independent() {
    let scene = scene().await;
    let independent = scene
        .speakers
        .enroll(EnrollSpeakerInput {
            profile_id: "person".into(),
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms: 1_200,
            end_ms: 5_600,
            confirmed: true,
        })
        .await
        .unwrap();
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let outcome = scene
        .executor
        .execute_claimed_individual(ExecuteSpeakerDecisionInput {
            decision_id: "decision-1".into(),
            claim_token: token_1,
        })
        .await
        .unwrap();
    let SpeakerDecisionExecution::Applied {
        correction_id,
        example,
        already_present,
    } = outcome
    else {
        panic!("expected applied queue decision");
    };
    assert!(already_present);
    assert_eq!(example.id, independent.id);
    assert_eq!(example.vector_dimensions, 2);
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert!(detail.corrections.iter().any(|correction| {
        correction.id == correction_id && correction.profile_id.as_deref() == Some("person")
    }));
    let sources = query_count(
        &scene,
        "SELECT COUNT(*) FROM voice_example_sources WHERE example_id = ?1",
        &independent.id,
    )
    .await;
    assert_eq!(sources, 0);
}

#[tokio::test]
async fn lost_claim_mid_inference_leaves_no_assignment_or_example() {
    let scene = scene().await;
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let task = spawn_execute(&scene, "decision-1", &token_1);
    wait_entered(&scene).await;

    assert_eq!(
        scene
            .store
            .recover_claimed_speaker_decisions("2026-01-01T00:01:01Z")
            .await
            .unwrap(),
        1
    );
    let reclaimed = scene
        .store
        .claim_next_speaker_decision("worker-2", "2026-01-01T00:02:00Z", "2026-01-01T00:03:00Z")
        .await
        .unwrap()
        .unwrap();
    let token_2 = reclaimed.claim.as_ref().unwrap().token.clone();
    assert_ne!(token_2, token_1);
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::ClaimLost
    ));
    assert_no_applied_evidence(&scene, "first").await;
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Claimed);
    assert_eq!(entry.claim.as_ref().unwrap().token, token_2);
    assert!(entry.outcome.is_none());
}

#[tokio::test]
async fn transient_extraction_failure_keeps_retry_available() {
    let scene = scene().await;
    scene.embeddings.fail.store(true, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    assert!(matches!(
        scene
            .executor
            .execute_claimed_individual(ExecuteSpeakerDecisionInput {
                decision_id: "decision-1".into(),
                claim_token: token_1,
            })
            .await
            .unwrap(),
        SpeakerDecisionExecution::Failed { .. }
    ));
    assert_no_applied_evidence(&scene, "first").await;
    let failed = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(failed.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        failed.outcome,
        Some(SpeakerDecisionOutcome::Failed { .. })
    ));

    enqueue(&scene, "decision-retry", "first", "person").await;
    let token_2 = claim(&scene, "decision-retry").await;
    let outcome = scene
        .executor
        .execute_claimed_individual(ExecuteSpeakerDecisionInput {
            decision_id: "decision-retry".into(),
            claim_token: token_2,
        })
        .await
        .unwrap();
    assert!(matches!(outcome, SpeakerDecisionExecution::Applied { .. }));
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert!(detail.corrections.iter().any(|correction| {
        correction.segment_id == "first"
            && correction.action == "assign"
            && correction.profile_id.as_deref() == Some("person")
    }));
    assert_eq!(scene.store.examples(Some("person")).await.unwrap().len(), 1);
}

#[tokio::test]
async fn changed_voice_model_during_processing_leaves_no_assignment_or_example() {
    let scene = scene().await;
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let task = spawn_execute(&scene, "decision-1", &token_1);
    wait_entered(&scene).await;

    *scene.models.embedding.lock().unwrap() = "speakrs-community-1-coreml".into();
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Conflict { .. }
    ));
    assert_no_applied_evidence(&scene, "first").await;
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Conflict { .. })
    ));
}

#[tokio::test]
async fn wrong_embedding_space_is_rejected_without_writes() {
    let scene = scene().await;
    *scene.embeddings.output_model.lock().unwrap() = Some("redimnet2-b2".into());
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let outcome = scene
        .executor
        .execute_claimed_individual(ExecuteSpeakerDecisionInput {
            decision_id: "decision-1".into(),
            claim_token: token_1,
        })
        .await
        .unwrap();
    assert!(matches!(outcome, SpeakerDecisionExecution::Failed { .. }));
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 1);
    assert_no_applied_evidence(&scene, "first").await;
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Failed { .. })
    ));
}

#[tokio::test]
async fn wrong_embedding_revision_is_rejected_without_writes() {
    let scene = scene().await;
    let (_, wrong_revision) = embedding_identity(SELECTED_VOICE_MODEL, "2").unwrap();
    *scene.embeddings.output_revision.lock().unwrap() = Some(wrong_revision);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let outcome = scene
        .executor
        .execute_claimed_individual(ExecuteSpeakerDecisionInput {
            decision_id: "decision-1".into(),
            claim_token: token_1,
        })
        .await
        .unwrap();
    assert!(matches!(outcome, SpeakerDecisionExecution::Failed { .. }));
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 1);
    assert_no_applied_evidence(&scene, "first").await;
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert!(detail.corrections.is_empty());
    assert!(
        scene
            .store
            .examples(Some("person"))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn unsupported_embedding_model_is_rejected_without_extraction() {
    let scene = scene().await;
    *scene.models.embedding.lock().unwrap() = "speakrs-community-9-experimental".into();
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let outcome = scene
        .executor
        .execute_claimed_individual(ExecuteSpeakerDecisionInput {
            decision_id: "decision-1".into(),
            claim_token: token_1,
        })
        .await
        .unwrap();
    assert!(matches!(outcome, SpeakerDecisionExecution::Skipped { .. }));
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 0);
    assert_no_applied_evidence(&scene, "first").await;
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Skipped { .. })
    ));
}

#[tokio::test]
async fn paused_post_embedding_file_identity_allows_other_queue_writes() {
    let scene = scene().await;
    scene.reader.pause_on_identify.store(2, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let task = spawn_execute(&scene, "decision-1", &token_1);
    tokio::time::timeout(WAIT, scene.reader.identify_entered.notified())
        .await
        .unwrap();
    assert_eq!(scene.reader.identify_calls.load(Ordering::SeqCst), 2);

    tokio::time::timeout(WAIT, async {
        enqueue(&scene, "decision-2", "second", "person").await;
    })
    .await
    .unwrap();
    assert!(matches!(
        tokio::time::timeout(
            WAIT,
            scene
                .store
                .cancel_speaker_decision("decision-2", "2026-01-01T00:00:01Z")
        )
        .await
        .unwrap()
        .unwrap(),
        CancelSpeakerDecisionOutcome::Cancelled(_)
    ));

    std::fs::write(&scene.audio, b"replaced synthetic owned audio").unwrap();
    scene.reader.identify_resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Conflict { .. }
    ));
    assert_no_applied_evidence(&scene, "first").await;
    let first = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        first.outcome,
        Some(SpeakerDecisionOutcome::Conflict { .. })
    ));
    let second = scene
        .store
        .speaker_decision_entry("decision-2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.status, SpeakerDecisionQueueStatus::Cancelled);
    assert!(second.outcome.is_none());
}

#[tokio::test]
async fn commit_file_witness_rejects_same_path_swap_and_rolls_back_both_writes() {
    let scene = scene().await;
    scene
        .reader
        .control
        .pause_on_unchanged
        .store(2, Ordering::SeqCst);
    enqueue(&scene, "decision-1", "first", "person").await;
    let token_1 = claim(&scene, "decision-1").await;
    let task = spawn_execute(&scene, "decision-1", &token_1);
    tokio::time::timeout(WAIT, scene.reader.control.unchanged_entered.notified())
        .await
        .unwrap();

    let replacement = scene.path.parent().unwrap().join("replacement.audio");
    std::fs::write(&replacement, b"replaced synthetic owned audio").unwrap();
    std::fs::rename(&replacement, &scene.audio).unwrap();
    scene.reader.control.unchanged_resume.notify_one();

    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Conflict { .. }
    ));
    assert_no_applied_evidence(&scene, "first").await;
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert!(detail.corrections.is_empty());
    assert!(
        scene
            .store
            .examples(Some("person"))
            .await
            .unwrap()
            .is_empty()
    );
    let entry = scene
        .store
        .speaker_decision_entry("decision-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Conflict { .. })
    ));
}

#[tokio::test]
async fn queued_unknown_decision_is_fast_and_teaches_nothing() {
    let scene = scene().await;
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let item = EnqueueSpeakerDecision {
        id: "unknown-1".into(),
        recording_id: "r".into(),
        decision: SpeakerDecisionKind::Individual {
            segment_id: "first".into(),
            profile_id: None,
        },
        evidence: SpeakerDecisionEvidence::review(&detail, &["first".into()]).unwrap(),
        enqueued_at: "2026-01-01T00:00:00Z".into(),
    };
    assert!(matches!(
        scene.store.enqueue_speaker_decision(&item).await.unwrap(),
        EnqueueSpeakerDecisionOutcome::Enqueued(_)
    ));
    let token = claim(&scene, "unknown-1").await;
    let outcome = scene
        .executor
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "unknown-1".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    let SpeakerDecisionExecution::AppliedWithoutTeaching { correction_id } = outcome else {
        panic!("expected direct Unknown");
    };
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 0);
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.corrections.len(), 1);
    assert_eq!(detail.corrections[0].id, correction_id);
    assert_eq!(detail.corrections[0].segment_id, "first");
    assert_eq!(detail.corrections[0].action, "unknown");
    assert_eq!(detail.corrections[0].profile_id, None);
    assert!(scene.store.examples(None).await.unwrap().is_empty());
    let entry = scene
        .store
        .speaker_decision_entry("unknown-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert_eq!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Applied {
            correction_ids: vec![correction_id],
        })
    );
}

#[tokio::test]
async fn queued_selected_group_mixes_single_and_joined_clips_atomically() {
    let scene = group_scene().await;
    let segments = ["short-b", "long", "short-a"];
    enqueue_group(&scene, "group-mixed", "person", &segments).await;
    let token = claim(&scene, "group-mixed").await;
    let outcome = scene
        .executor
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "group-mixed".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    let SpeakerDecisionExecution::AppliedGroup {
        correction_ids,
        examples,
    } = outcome
    else {
        panic!("expected applied selected group");
    };
    assert_eq!(correction_ids.len(), 3);
    assert_eq!(examples.len(), 2);
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 2);

    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let mut by_segment = std::collections::BTreeMap::new();
    for segment in ["long", "short-a", "short-b"] {
        let correction = detail
            .corrections
            .iter()
            .find(|correction| correction.segment_id == segment)
            .unwrap();
        assert_eq!(correction.action, "assign");
        assert_eq!(correction.profile_id.as_deref(), Some("person"));
        by_segment.insert(segment, correction.id.clone());
    }
    let saved = scene.store.examples(Some("person")).await.unwrap();
    assert_eq!(saved.len(), 2);
    let mut spans: Vec<_> = saved
        .iter()
        .map(|example| (example.start_ms, example.end_ms))
        .collect();
    spans.sort();
    assert_eq!(spans, [(1_200, 5_600), (7_000, 11_400)]);

    let links = group_links(&scene).await;
    assert_eq!(links.len(), 3);
    let long = links
        .iter()
        .find(|(_, segment, _)| segment == "long")
        .unwrap();
    let short_a = links
        .iter()
        .find(|(_, segment, _)| segment == "short-a")
        .unwrap();
    let short_b = links
        .iter()
        .find(|(_, segment, _)| segment == "short-b")
        .unwrap();
    assert_ne!(long.0, short_a.0);
    assert_eq!(short_a.0, short_b.0);
    for (_, segment, decision) in &links {
        assert_eq!(by_segment[segment.as_str()], *decision);
    }
    assert_eq!(correction_ids.len(), by_segment.len());

    let entry = scene
        .store
        .speaker_decision_entry("group-mixed")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert_eq!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Applied {
            correction_ids: correction_ids.clone(),
        })
    );
}

#[tokio::test]
async fn queued_selected_group_cancellation_on_later_clip_leaves_no_writes() {
    let scene = group_scene().await;
    let segments = ["long", "short-a", "short-b"];
    enqueue_group(&scene, "group-cancel", "person", &segments).await;
    let token = claim(&scene, "group-cancel").await;
    scene.embeddings.pause_on_call.store(2, Ordering::SeqCst);
    let task = spawn_execute(&scene, "group-cancel", &token);
    wait_entered(&scene).await;
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 2);
    assert!(matches!(
        scene
            .store
            .cancel_speaker_decision("group-cancel", "2026-01-01T00:00:01Z")
            .await
            .unwrap(),
        CancelSpeakerDecisionOutcome::Cancelled(_)
    ));
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Cancelled
    ));
    assert_group_not_applied(&scene, &segments).await;
    let entry = scene
        .store
        .speaker_decision_entry("group-cancel")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Cancelled);
    assert!(entry.outcome.is_none());
}

#[tokio::test]
async fn queued_selected_group_staleness_on_later_member_leaves_no_writes() {
    let scene = group_scene().await;
    let segments = ["long", "short-a", "short-b"];
    enqueue_group(&scene, "group-stale", "person", &segments).await;
    let token = claim(&scene, "group-stale").await;
    scene.embeddings.pause_on_call.store(2, Ordering::SeqCst);
    let task = spawn_execute(&scene, "group-stale", &token);
    wait_entered(&scene).await;
    scene
        .speakers
        .correct(CorrectSegmentInput {
            segment_id: "short-b".into(),
            profile_id: None,
            text: Some("Changed while the group was processing".into()),
            action: "text".into(),
        })
        .await
        .unwrap();
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Conflict { .. }
    ));
    assert_group_not_applied(&scene, &segments).await;
    let entry = scene
        .store
        .speaker_decision_entry("group-stale")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Conflict { .. })
    ));
}

#[tokio::test]
async fn queued_selected_group_blocked_member_leaves_no_writes() {
    let scene = group_scene().await;
    let segments = ["long", "short-a", "short-b"];
    enqueue_group(&scene, "group-blocked", "person", &segments).await;
    let token = claim(&scene, "group-blocked").await;
    scene
        .speakers
        .enroll(EnrollSpeakerInput {
            profile_id: "other".into(),
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms: 7_000,
            end_ms: 11_400,
            confirmed: true,
        })
        .await
        .unwrap();
    let outcome = scene
        .executor
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "group-blocked".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    assert!(matches!(outcome, SpeakerDecisionExecution::Skipped { .. }));
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 0);
    assert_group_not_applied(&scene, &segments).await;
    assert_eq!(scene.store.examples(Some("other")).await.unwrap().len(), 1);
    let entry = scene
        .store
        .speaker_decision_entry("group-blocked")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Skipped { .. })
    ));
}

#[tokio::test]
async fn queued_selected_group_failure_on_later_clip_retries_atomically() {
    let scene = group_scene().await;
    let segments = ["long", "short-a", "short-b"];
    enqueue_group(&scene, "group-retry-failed", "person", &segments).await;
    let token = claim(&scene, "group-retry-failed").await;
    scene.embeddings.fail_on_call.store(2, Ordering::SeqCst);
    let failed = scene
        .executor
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "group-retry-failed".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    assert!(matches!(failed, SpeakerDecisionExecution::Failed { .. }));
    assert_group_not_applied(&scene, &segments).await;
    let entry = scene
        .store
        .speaker_decision_entry("group-retry-failed")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        entry.outcome,
        Some(SpeakerDecisionOutcome::Failed { .. })
    ));

    enqueue_group(&scene, "group-retry", "person", &segments).await;
    let token = claim(&scene, "group-retry").await;
    let outcome = scene
        .executor
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "group-retry".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        SpeakerDecisionExecution::AppliedGroup {
            correction_ids,
            examples,
        } if correction_ids.len() == 3 && examples.len() == 2
    ));
    assert_eq!(scene.store.examples(Some("person")).await.unwrap().len(), 2);
    assert_eq!(group_links(&scene).await.len(), 3);
}

#[tokio::test]
async fn queued_selected_group_undo_retires_the_joined_example_only() {
    let scene = group_scene().await;
    let segments = ["long", "short-a", "short-b"];
    enqueue_group(&scene, "group-undo", "person", &segments).await;
    let token = claim(&scene, "group-undo").await;
    let outcome = scene
        .executor
        .execute_claimed(ExecuteSpeakerDecisionInput {
            decision_id: "group-undo".into(),
            claim_token: token,
        })
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        SpeakerDecisionExecution::AppliedGroup { .. }
    ));
    assert_eq!(scene.store.examples(Some("person")).await.unwrap().len(), 2);

    scene.speakers.undo("short-a").await.unwrap();
    let saved = scene.store.examples(Some("person")).await.unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!((saved[0].start_ms, saved[0].end_ms), (1_200, 5_600));
    let links = group_links(&scene).await;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].1, "long");
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert!(
        detail
            .corrections
            .iter()
            .any(|correction| correction.segment_id == "short-a" && correction.action == "undo")
    );
}

#[tokio::test]
async fn queued_selected_group_cancellation_during_first_clip_stops_further_inference() {
    let scene = group_scene().await;
    let segments = ["long", "short-a", "short-b"];
    enqueue_group(&scene, "group-cancel-first", "person", &segments).await;
    let token = claim(&scene, "group-cancel-first").await;
    scene.embeddings.pause_on_call.store(1, Ordering::SeqCst);
    let task = spawn_execute(&scene, "group-cancel-first", &token);
    wait_entered(&scene).await;
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        scene
            .store
            .cancel_speaker_decision("group-cancel-first", "2026-01-01T00:00:01Z")
            .await
            .unwrap(),
        CancelSpeakerDecisionOutcome::Cancelled(_)
    ));
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::Cancelled
    ));
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 1);
    assert_group_not_applied(&scene, &segments).await;
    let entry = scene
        .store
        .speaker_decision_entry("group-cancel-first")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Cancelled);
    assert!(entry.outcome.is_none());
}

#[tokio::test]
async fn queued_selected_group_lost_claim_during_first_clip_stops_further_inference() {
    let scene = group_scene().await;
    let segments = ["long", "short-a", "short-b"];
    enqueue_group(&scene, "group-lost-first", "person", &segments).await;
    let token_1 = claim(&scene, "group-lost-first").await;
    scene.embeddings.pause_on_call.store(1, Ordering::SeqCst);
    let task = spawn_execute(&scene, "group-lost-first", &token_1);
    wait_entered(&scene).await;
    assert_eq!(
        scene
            .store
            .recover_claimed_speaker_decisions("2026-01-01T00:02:00Z")
            .await
            .unwrap(),
        1
    );
    let reclaimed = scene
        .store
        .claim_next_speaker_decision("worker-2", "2026-01-01T00:03:00Z", "2026-01-01T00:04:00Z")
        .await
        .unwrap()
        .unwrap();
    let token_2 = reclaimed.claim.as_ref().unwrap().token.clone();
    assert_ne!(token_2, token_1);
    scene.embeddings.resume.notify_one();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        SpeakerDecisionExecution::ClaimLost
    ));
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 1);
    assert_group_not_applied(&scene, &segments).await;
    let entry = scene
        .store
        .speaker_decision_entry("group-lost-first")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Claimed);
    assert_eq!(entry.claim.as_ref().unwrap().token, token_2);
    assert!(entry.outcome.is_none());
}

#[tokio::test]
async fn runner_holds_first_execution_while_49_mixed_decisions_enqueue_without_waiting() {
    let scene = group_scene().await;
    let runner = queue_runner(&scene, SpeakerDecisionQueueRunnerConfig::new("runner-bulk"));
    let mut events = runner.subscribe();
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    runner.start().unwrap();
    let first = individual_item(&scene, "runner-first", "long", "person").await;
    runner.enqueue(&first).await.unwrap();
    wait_entered(&scene).await;
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 1);

    let extras = mixed_extra_items(&scene, "bulk").await;
    tokio::time::timeout(WAIT, async {
        for item in &extras {
            assert!(matches!(
                runner.enqueue(item).await.unwrap(),
                EnqueueSpeakerDecisionOutcome::Enqueued(_)
            ));
        }
    })
    .await
    .expect("enqueues must not wait for held execution");

    let queue = scene.store.speaker_decision_queue("r").await.unwrap();
    assert_eq!(queue.len(), 50);
    assert!(queue.iter().any(|entry| {
        entry.id == "runner-first" && entry.status == SpeakerDecisionQueueStatus::Claimed
    }));
    assert_eq!(
        queue
            .iter()
            .filter(|entry| entry.status == SpeakerDecisionQueueStatus::Queued)
            .count(),
        49
    );

    tokio::time::timeout(WAIT, async {
        for item in &extras {
            assert!(matches!(
                scene
                    .store
                    .cancel_speaker_decision(&item.id, "2026-01-01T00:00:01Z")
                    .await
                    .unwrap(),
                CancelSpeakerDecisionOutcome::Cancelled(_)
            ));
        }
    })
    .await
    .unwrap();
    scene.embeddings.resume.notify_one();
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Settled {
                decision_id,
                outcome: SpeakerDecisionExecution::Applied { .. },
                ..
            } if decision_id == "runner-first"
        )
    })
    .await;
    runner.shutdown().await.unwrap();

    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.corrections.len(), 1);
    assert_eq!(detail.corrections[0].segment_id, "long");
    assert_eq!(detail.corrections[0].action, "assign");
    assert_eq!(scene.store.examples(Some("person")).await.unwrap().len(), 1);
    let queue = scene.store.speaker_decision_queue("r").await.unwrap();
    assert_eq!(queue.len(), 50);
    assert_eq!(
        queue
            .iter()
            .filter(|entry| entry.status == SpeakerDecisionQueueStatus::Settled)
            .count(),
        1
    );
    assert_eq!(
        queue
            .iter()
            .filter(|entry| entry.status == SpeakerDecisionQueueStatus::Cancelled)
            .count(),
        49
    );
}

#[tokio::test]
async fn runner_starts_queued_work_and_wakes_when_idle_on_enqueue() {
    let scene = scene().await;
    let runner = queue_runner(&scene, SpeakerDecisionQueueRunnerConfig::new("runner-wake"));
    let mut events = runner.subscribe();
    let first = unknown_item(&scene, "runner-start", "first").await;
    scene.store.enqueue_speaker_decision(&first).await.unwrap();
    runner.start().unwrap();
    assert!(matches!(
        runner.start(),
        Err(SpeakerDecisionQueueRunnerError::AlreadyRunning)
    ));
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Settled {
                decision_id,
                outcome: SpeakerDecisionExecution::AppliedWithoutTeaching { .. },
                ..
            } if decision_id == "runner-start"
        )
    })
    .await;
    wait_for_runner_event(&mut events, |event| {
        matches!(event, SpeakerDecisionQueueRunnerEvent::Idle)
    })
    .await;

    let second = unknown_item(&scene, "runner-wake", "second").await;
    runner.enqueue(&second).await.unwrap();
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Claimed { decision_id, .. }
                if decision_id == "runner-wake"
        )
    })
    .await;
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Settled {
                decision_id,
                outcome: SpeakerDecisionExecution::AppliedWithoutTeaching { .. },
                ..
            } if decision_id == "runner-wake"
        )
    })
    .await;
    runner.shutdown().await.unwrap();
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.corrections.len(), 2);
    assert!(detail.corrections.iter().all(|correction| {
        correction.action == "unknown"
            && correction.profile_id.is_none()
            && (correction.segment_id == "first" || correction.segment_id == "second")
    }));
}

#[tokio::test]
async fn runner_cancellation_settles_cancelled_without_writes() {
    let scene = scene().await;
    let runner = queue_runner(
        &scene,
        SpeakerDecisionQueueRunnerConfig::new("runner-cancel"),
    );
    let mut events = runner.subscribe();
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    runner.start().unwrap();
    let item = individual_item(&scene, "runner-cancel-work", "first", "person").await;
    runner.enqueue(&item).await.unwrap();
    wait_entered(&scene).await;
    assert!(matches!(
        scene
            .store
            .cancel_speaker_decision("runner-cancel-work", "2026-01-01T00:00:01Z")
            .await
            .unwrap(),
        CancelSpeakerDecisionOutcome::Cancelled(_)
    ));
    scene.embeddings.resume.notify_one();
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Settled {
                decision_id,
                outcome: SpeakerDecisionExecution::Cancelled,
                ..
            } if decision_id == "runner-cancel-work"
        )
    })
    .await;
    runner.shutdown().await.unwrap();
    assert_no_applied_evidence(&scene, "first").await;
    let entry = scene
        .store
        .speaker_decision_entry("runner-cancel-work")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Cancelled);
    assert!(entry.outcome.is_none());
}

#[tokio::test]
async fn runner_failure_isolation_continues_without_hot_retrying_failed_work() {
    let scene = scene().await;
    let first = individual_item(&scene, "runner-fail", "first", "person").await;
    let second = unknown_item(&scene, "runner-after", "second").await;
    scene.store.enqueue_speaker_decision(&first).await.unwrap();
    scene.store.enqueue_speaker_decision(&second).await.unwrap();
    scene.embeddings.fail_on_call.store(1, Ordering::SeqCst);
    let runner = queue_runner(
        &scene,
        SpeakerDecisionQueueRunnerConfig::new("runner-failures"),
    );
    let mut events = runner.subscribe();
    runner.start().unwrap();
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Settled {
                decision_id,
                outcome: SpeakerDecisionExecution::Failed { .. },
                ..
            } if decision_id == "runner-fail"
        )
    })
    .await;
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Settled {
                decision_id,
                outcome: SpeakerDecisionExecution::AppliedWithoutTeaching { .. },
                ..
            } if decision_id == "runner-after"
        )
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(scene.embeddings.calls.load(Ordering::SeqCst), 1);
    runner.shutdown().await.unwrap();

    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.corrections.len(), 1);
    assert_eq!(detail.corrections[0].segment_id, "second");
    assert_eq!(detail.corrections[0].action, "unknown");
    assert!(scene.store.examples(None).await.unwrap().is_empty());
    assert!(matches!(
        scene
            .store
            .speaker_decision_entry("runner-fail")
            .await
            .unwrap()
            .unwrap()
            .outcome,
        Some(SpeakerDecisionOutcome::Failed { .. })
    ));
}

#[tokio::test]
async fn runner_renews_live_claim_while_slow_work_runs() {
    let scene = scene().await;
    let mut config = SpeakerDecisionQueueRunnerConfig::new("runner-renew");
    config.claim_duration = Duration::from_millis(250);
    config.renew_every = Duration::from_millis(50);
    let runner = queue_runner(&scene, config);
    let mut events = runner.subscribe();
    scene.embeddings.pause_on_call.store(1, Ordering::SeqCst);
    runner.start().unwrap();
    let item = individual_item(&scene, "runner-renew-work", "first", "person").await;
    runner.enqueue(&item).await.unwrap();
    wait_entered(&scene).await;
    let initial = scene
        .store
        .speaker_decision_entry("runner-renew-work")
        .await
        .unwrap()
        .unwrap();
    let token = initial.claim.as_ref().unwrap().token.clone();
    let initial_expiry = initial.claim.as_ref().unwrap().expires_at.clone();

    tokio::time::sleep(Duration::from_millis(350)).await;
    let renewed = scene
        .store
        .speaker_decision_entry("runner-renew-work")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renewed.status, SpeakerDecisionQueueStatus::Claimed);
    assert_eq!(renewed.claim.as_ref().unwrap().token, token);
    let renewed_expiry = renewed.claim.as_ref().unwrap().expires_at.clone();
    assert!(renewed_expiry > initial_expiry);
    assert_eq!(
        scene
            .store
            .recover_claimed_speaker_decisions(&initial_expiry)
            .await
            .unwrap(),
        0
    );
    scene.embeddings.resume.notify_one();
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Settled {
                decision_id,
                outcome: SpeakerDecisionExecution::Applied { .. },
                ..
            } if decision_id == "runner-renew-work"
        )
    })
    .await;
    runner.shutdown().await.unwrap();
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.corrections.len(), 1);
    assert_eq!(detail.corrections[0].action, "assign");
}

#[tokio::test]
async fn runner_relaunch_recovers_already_expired_work() {
    let scene = scene().await;
    let item = unknown_item(&scene, "runner-restart-expired", "first").await;
    scene.store.enqueue_speaker_decision(&item).await.unwrap();
    let now = Utc::now();
    let claimed = scene
        .store
        .claim_next_speaker_decision(
            "old-runner",
            &runner_stamp(now - ChronoDuration::seconds(10)),
            &runner_stamp(now - ChronoDuration::seconds(5)),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, "runner-restart-expired");
    let runner = queue_runner(
        &scene,
        SpeakerDecisionQueueRunnerConfig::new("runner-restart"),
    );
    let mut events = runner.subscribe();
    runner.start().unwrap();
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Recovered { count } if *count >= 1
        )
    })
    .await;
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Settled {
                decision_id,
                outcome: SpeakerDecisionExecution::AppliedWithoutTeaching { .. },
                ..
            } if decision_id == "runner-restart-expired"
        )
    })
    .await;
    runner.shutdown().await.unwrap();
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.corrections.len(), 1);
    assert_eq!(detail.corrections[0].action, "unknown");
    let entry = scene
        .store
        .speaker_decision_entry("runner-restart-expired")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(entry.status, SpeakerDecisionQueueStatus::Settled);
    assert!(entry.claim.is_none());
}

#[tokio::test]
async fn runner_relaunch_recovers_a_claim_that_expires_later() {
    let scene = scene().await;
    let item = unknown_item(&scene, "runner-restart-later", "first").await;
    scene.store.enqueue_speaker_decision(&item).await.unwrap();
    let now = Utc::now();
    let claimed = scene
        .store
        .claim_next_speaker_decision(
            "old-runner",
            &runner_stamp(now),
            &runner_stamp(now + ChronoDuration::milliseconds(350)),
        )
        .await
        .unwrap()
        .unwrap();
    let old_token = claimed.claim.as_ref().unwrap().token.clone();
    let runner = queue_runner(
        &scene,
        SpeakerDecisionQueueRunnerConfig::new("runner-later"),
    );
    let mut events = runner.subscribe();
    runner.start().unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let live = scene
        .store
        .speaker_decision_entry("runner-restart-later")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(live.status, SpeakerDecisionQueueStatus::Claimed);
    assert_eq!(live.claim.as_ref().unwrap().token, old_token);
    assert!(
        scene
            .store
            .detail("r")
            .await
            .unwrap()
            .unwrap()
            .corrections
            .is_empty()
    );
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Settled {
                decision_id,
                outcome: SpeakerDecisionExecution::AppliedWithoutTeaching { .. },
                ..
            } if decision_id == "runner-restart-later"
        )
    })
    .await;
    runner.shutdown().await.unwrap();
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.corrections.len(), 1);
    assert_eq!(detail.corrections[0].segment_id, "first");
}

#[tokio::test]
async fn claim_renewal_requires_the_exact_owner_token() {
    let scene = scene().await;
    let item = unknown_item(&scene, "renew-token", "first").await;
    scene.store.enqueue_speaker_decision(&item).await.unwrap();
    let claimed = scene
        .store
        .claim_next_speaker_decision("owner-a", "2026-01-01T00:00:00Z", "2026-01-01T00:01:00Z")
        .await
        .unwrap()
        .unwrap();
    let token = claimed.claim.as_ref().unwrap().token.clone();
    let first_expiry = claimed.claim.as_ref().unwrap().expires_at.clone();
    assert!(
        !scene
            .store
            .renew_speaker_decision_claim(
                "renew-token",
                "wrong-owner-token",
                "2026-01-01T00:02:00Z",
            )
            .await
            .unwrap()
    );
    let unchanged = scene
        .store
        .speaker_decision_entry("renew-token")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.claim.as_ref().unwrap().owner, "owner-a");
    assert_eq!(unchanged.claim.as_ref().unwrap().token, token);
    assert_eq!(unchanged.claim.as_ref().unwrap().expires_at, first_expiry);
    assert!(
        scene
            .store
            .renew_speaker_decision_claim("renew-token", &token, "2026-01-01T00:02:00Z",)
            .await
            .unwrap()
    );
    let renewed = scene
        .store
        .speaker_decision_entry("renew-token")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renewed.claim.as_ref().unwrap().owner, "owner-a");
    assert_eq!(renewed.claim.as_ref().unwrap().token, token);
    assert_eq!(
        renewed.claim.as_ref().unwrap().expires_at,
        "2026-01-01T00:02:00.000000000Z"
    );
}

#[tokio::test]
async fn runner_shutdown_finishes_current_work_and_leaves_next_queued() {
    let scene = scene().await;
    let runner = Arc::new(queue_runner(
        &scene,
        SpeakerDecisionQueueRunnerConfig::new("runner-shutdown"),
    ));
    let mut events = runner.subscribe();
    scene.embeddings.hold.store(true, Ordering::SeqCst);
    runner.start().unwrap();
    let first = individual_item(&scene, "runner-shutdown-first", "first", "person").await;
    runner.enqueue(&first).await.unwrap();
    wait_entered(&scene).await;
    let second = unknown_item(&scene, "runner-shutdown-second", "second").await;
    runner.enqueue(&second).await.unwrap();
    let shutdown_runner = runner.clone();
    let shutdown = tokio::spawn(async move { shutdown_runner.shutdown().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!shutdown.is_finished());
    scene.embeddings.resume.notify_one();
    shutdown.await.unwrap().unwrap();
    wait_for_runner_event(&mut events, |event| {
        matches!(
            event,
            SpeakerDecisionQueueRunnerEvent::Settled {
                decision_id,
                outcome: SpeakerDecisionExecution::Applied { .. },
                ..
            } if decision_id == "runner-shutdown-first"
        )
    })
    .await;
    wait_for_runner_event(&mut events, |event| {
        matches!(event, SpeakerDecisionQueueRunnerEvent::Stopped)
    })
    .await;
    let first = scene
        .store
        .speaker_decision_entry("runner-shutdown-first")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        first.outcome,
        Some(SpeakerDecisionOutcome::Applied { .. })
    ));
    let second = scene
        .store
        .speaker_decision_entry("runner-shutdown-second")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.status, SpeakerDecisionQueueStatus::Queued);
    assert!(second.claim.is_none());
}
