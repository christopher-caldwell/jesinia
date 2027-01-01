//! One claimed individual named-speaker decision over synthetic audio.
use super::*;
use jesinia_application::{
    CapabilityError, LocalModels, ModelInfo, ModelSelection,
    audio_locations::{AudioFileIdentity, AudioFileIdentityReader, AudioFileWitness},
    processing::{EmbeddingOutput, EmbeddingRequest, RunWrites, VoiceEmbeddings},
    recording_work::RecordingWorkOwnership,
    speakers::*,
};
use jesinia_domain::recognition::embedding_identity;
use jesinia_infrastructure::audio::LocalAudioIdentity;
use jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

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
