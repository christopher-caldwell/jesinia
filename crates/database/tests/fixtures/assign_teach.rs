//! Naming one turn and teaching from it. Synthetic audio bytes and vectors only.
use super::*;
#[path = "batch_teach.rs"]
mod batch;
use jesinia_application::processing::{EmbeddingOutput, EmbeddingRequest, VoiceEmbeddings};
use jesinia_application::speakers::*;
use jesinia_application::{LibraryQueries, PersistenceError, RecordingDetail};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Default)]
struct Engine {
    fail: Mutex<bool>,
    /// Fails only this extraction, counting from one.
    fail_call: Mutex<Option<usize>>,
    /// Holds extraction until released, so records can change meanwhile.
    pause: Mutex<Option<Arc<Pause>>>,
    calls: Mutex<usize>,
}

#[derive(Default)]
struct Pause {
    entered: Notify,
    resume: Notify,
}

#[async_trait::async_trait]
impl VoiceEmbeddings for Engine {
    async fn embed(
        &self,
        _: &EmbeddingRequest,
    ) -> Result<EmbeddingOutput, jesinia_application::CapabilityError> {
        let call = {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        let pause = self.pause.lock().unwrap().take();
        if let Some(pause) = pause {
            pause.entered.notify_one();
            pause.resume.notified().await;
        }
        if *self.fail.lock().unwrap() || *self.fail_call.lock().unwrap() == Some(call) {
            return Err(jesinia_application::CapabilityError::message(
                "synthetic model failure",
            ));
        }
        Ok(EmbeddingOutput {
            model: "test".into(),
            revision: "1".into(),
            vector: vec![1., 0.],
            metrics: json!({}),
        })
    }
}

const TURN: &str = "segment";

/// Fails one named read call, counting from one, after names are saved.
#[derive(Default)]
struct ReadFaults {
    detail: Mutex<Option<usize>>,
    examples: Mutex<Option<usize>>,
    detail_calls: Mutex<usize>,
    examples_calls: Mutex<usize>,
}

impl ReadFaults {
    fn fail_detail_at(&self, call: usize) {
        *self.detail.lock().unwrap() = Some(call);
    }

    fn fail_examples_at(&self, call: usize) {
        *self.examples.lock().unwrap() = Some(call);
    }
}

struct FaultyReads {
    store: Arc<SqliteStore>,
    faults: Arc<ReadFaults>,
}

#[async_trait::async_trait]
impl LibraryQueries for FaultyReads {
    async fn list(&self, search: Option<&str>) -> Result<Vec<Recording>, PersistenceError> {
        self.store.list(search).await
    }

    async fn detail(&self, id: &str) -> Result<Option<RecordingDetail>, PersistenceError> {
        let call = {
            let mut calls = self.faults.detail_calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        if *self.faults.detail.lock().unwrap() == Some(call) {
            return Err(PersistenceError::new(std::io::Error::other(
                "synthetic detail read failure",
            )));
        }
        self.store.detail(id).await
    }
}

#[async_trait::async_trait]
impl SpeakerQueries for FaultyReads {
    async fn example_counts(&self) -> Result<Vec<VoiceExampleCount>, PersistenceError> {
        self.store.example_counts().await
    }

    async fn profiles(&self) -> Result<Vec<SpeakerProfile>, PersistenceError> {
        self.store.profiles().await
    }

    async fn examples(&self, profile: Option<&str>) -> Result<Vec<VoiceExample>, PersistenceError> {
        let call = {
            let mut calls = self.faults.examples_calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        if *self.faults.examples.lock().unwrap() == Some(call) {
            return Err(PersistenceError::new(std::io::Error::other(
                "synthetic examples read failure",
            )));
        }
        self.store.examples(profile).await
    }

    async fn example_audio_links(
        &self,
        recording_id: &str,
    ) -> Result<Vec<ExampleAudioLink>, PersistenceError> {
        self.store.example_audio_links(recording_id).await
    }

    async fn me(&self) -> Result<Option<String>, PersistenceError> {
        self.store.me().await
    }

    async fn segment(&self, id: &str) -> Result<Option<TranscriptSegment>, PersistenceError> {
        self.store.segment(id).await
    }

    async fn corrections(&self, segment_id: &str) -> Result<Vec<Correction>, PersistenceError> {
        self.store.corrections(segment_id).await
    }

    async fn suggestions(
        &self,
        recording_id: Option<&str>,
    ) -> Result<Vec<SpeakerSuggestion>, PersistenceError> {
        self.store.suggestions(recording_id).await
    }

    async fn suggestion(&self, id: &str) -> Result<Option<SpeakerSuggestion>, PersistenceError> {
        self.store.suggestion(id).await
    }
}

struct Scene {
    tmp: tempfile::TempDir,
    store: Arc<SqliteStore>,
    service: SpeakerService,
    engine: Arc<Engine>,
    faults: Arc<ReadFaults>,
    person: String,
    other: String,
}

impl Scene {
    async fn new() -> Self {
        Self::with(|_| {}).await
    }

    /// One 4.4 second turn, unless the fixture is changed.
    async fn with(change: impl FnOnce(&mut ImportBundle)) -> Self {
        let (tmp, store) = database().await;
        let mut fixture = bundle();
        let audio = tmp.path().join("synthetic.audio");
        std::fs::write(&audio, b"synthetic owned audio").unwrap();
        fixture.tracks[0].available = true;
        fixture.tracks[0].path = audio.to_string_lossy().into_owned();
        fixture.segments[0].track_id = Some("track".into());
        fixture.segments[0].start_ms = Some(4000);
        fixture.segments[0].end_ms = Some(8400);
        change(&mut fixture);
        store.import(&fixture).await.unwrap();
        let store = Arc::new(store);
        let faults = Arc::new(ReadFaults::default());
        let reads = Arc::new(FaultyReads {
            store: store.clone(),
            faults: faults.clone(),
        });
        let engine = Arc::new(Engine::default());
        let service = SpeakerService::new(
            reads.clone(),
            store.clone(),
            reads,
            engine.clone(),
            Arc::new(FixtureModels),
            store.clone(),
            Arc::new(
                jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                    &tmp.path().join("test.db"),
                ),
            ),
            Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
        );
        let person = service.create("Synthetic person").await.unwrap().id;
        let other = service.create("Synthetic other").await.unwrap().id;
        Self {
            tmp,
            store,
            service,
            engine,
            faults,
            person,
            other,
        }
    }

    async fn shown(&self) -> ReviewedTurn {
        let detail = self.store.detail("r").await.unwrap().unwrap();
        detail.reviewed_turn(TURN).unwrap()
    }

    fn input(&self, turn: ReviewedTurn) -> AssignAndTeachInput {
        AssignAndTeachInput {
            turn,
            profile_id: self.person.clone(),
            confirmed: true,
        }
    }

    async fn name(&self) -> AssignAndTeachResult {
        let input = self.input(self.shown().await);
        self.service.assign_and_teach(input).await.unwrap()
    }

    async fn correct(&self, action: &str, profile: Option<&str>, text: Option<&str>) {
        self.service
            .correct(CorrectSegmentInput {
                segment_id: TURN.into(),
                profile_id: profile.map(str::to_owned),
                text: text.map(str::to_owned),
                action: action.into(),
            })
            .await
            .unwrap();
    }

    async fn corrections(&self) -> usize {
        self.store.corrections(TURN).await.unwrap().len()
    }

    async fn examples(&self) -> usize {
        self.service.examples(None).await.unwrap().len()
    }

    /// Speaker detection for the second source, on the meeting clock.
    async fn detect_second(&self, intervals: serde_json::Value) {
        self.publish("second-detection", "second", intervals).await;
    }

    async fn detect(&self, speakers: &[&str]) {
        let intervals: Vec<_> = speakers
            .iter()
            .map(|speaker| {
                json!({"start_ms":3000,"end_ms":10000,"speaker":speaker,"track_id":"track"})
            })
            .collect();
        self.publish("detection", "track", json!(intervals)).await;
    }

    async fn publish(&self, id: &str, track: &str, intervals: serde_json::Value) {
        let mut run = ProcessingRun {
            id: id.into(),
            recording_id: "r".into(),
            kind: "diarization".into(),
            model: "test".into(),
            model_revision: "1".into(),
            status: "running".into(),
            started_at: "now".into(),
            completed_at: None,
            configuration: json!({"track":{"id":track},"request":{}}),
            result: json!({}),
            error: None,
        };
        self.store.start(&run).await.unwrap();
        run.status = "completed".into();
        run.result = json!({"intervals":intervals});
        self.store.finish(&run, &[]).await.unwrap();
    }

    /// Name the turn, and make `change` while its voice is being extracted.
    async fn name_during(&self, change: impl AsyncFnOnce()) -> AssignAndTeachResult {
        let pause = Arc::new(Pause::default());
        *self.engine.pause.lock().unwrap() = Some(pause.clone());
        let input = self.input(self.shown().await);
        let service = self.service.clone();
        let naming = tokio::spawn(async move { service.assign_and_teach(input).await });
        tokio::time::timeout(Duration::from_secs(10), pause.entered.notified())
            .await
            .expect("extraction started");
        change().await;
        pause.resume.notify_one();
        naming.await.unwrap().unwrap()
    }
}

fn skipped(result: &AssignAndTeachResult) -> TeachingSkip {
    match result.teaching {
        TeachingOutcome::Skipped(skip) => skip,
        ref other => panic!("expected a skip, got {other:?}"),
    }
}

fn retry_of(result: &AssignAndTeachResult) -> TeachingRetry {
    match &result.teaching {
        TeachingOutcome::Retryable { retry, .. } => (**retry).clone(),
        other => panic!("expected a retry, got {other:?}"),
    }
}

#[tokio::test]
async fn naming_a_turn_saves_the_label_and_one_linked_example() {
    let scene = Scene::new().await;
    let first = scene.name().await;
    let TeachingOutcome::Saved(example) = &first.teaching else {
        panic!("{:?}", first.teaching)
    };
    assert_eq!((example.start_ms, example.end_ms), (1200, 5600));
    let pool = open_existing(&scene.tmp.path().join("test.db"))
        .await
        .unwrap();
    let source: (String, String) =
        sqlx::query_as("SELECT segment_id, decision_id FROM voice_example_sources")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(source, (TURN.to_owned(), first.correction_id.clone()));

    // Naming the same person again is a new decision but no second example.
    let again = scene.name().await;
    assert!(matches!(
        &again.teaching,
        TeachingOutcome::AlreadyPresent(found) if found.id == example.id
    ));
    assert_eq!((scene.corrections().await, scene.examples().await), (2, 1));

    // Removing the attribution retires what naming taught.
    scene.correct("unknown", None, None).await;
    assert_eq!(scene.examples().await, 0);
}

#[tokio::test]
async fn ordinary_corrections_only_label_and_confirmation_is_required() {
    let scene = Scene::new().await;
    let mut input = scene.input(scene.shown().await);
    input.confirmed = false;
    assert!(matches!(
        scene.service.assign_and_teach(input).await,
        Err(AssignSpeakerError::ConfirmationRequired(_))
    ));
    assert_eq!(scene.corrections().await, 0);
    scene.correct("assign", Some(&scene.person), None).await;
    assert_eq!(scene.examples().await, 0);
    assert_eq!(*scene.engine.calls.lock().unwrap(), 0);
}

#[tokio::test]
async fn short_long_and_sourceless_turns_keep_their_label_and_teach_nothing() {
    for (end_ms, expected) in [
        (6000, TeachingSkip::TooShort),
        (35_000, TeachingSkip::TooLong),
    ] {
        let scene = Scene::with(|fixture| {
            fixture.tracks[0].duration_ms = Some(60_000);
            fixture.segments[0].end_ms = Some(end_ms);
        })
        .await;
        assert_eq!(skipped(&scene.name().await), expected);
        assert_eq!((scene.corrections().await, scene.examples().await), (1, 0));
        assert_eq!(*scene.engine.calls.lock().unwrap(), 0);
    }
    let scene = Scene::with(|fixture| fixture.segments[0].track_id = None).await;
    assert_eq!(skipped(&scene.name().await), TeachingSkip::NoAudioSource);
}

#[tokio::test]
async fn mixed_and_overlapping_audio_is_not_taught() {
    let scene = Scene::new().await;
    scene.detect(&["a", "b"]).await;
    assert_eq!(skipped(&scene.name().await), TeachingSkip::SeveralVoices);

    // Another turn spoken over this one, here on the same source.
    let scene = Scene::with(|fixture| {
        let mut over = fixture.segments[0].clone();
        over.id = "over".into();
        over.ordinal = 1;
        over.start_ms = Some(8000);
        over.end_ms = Some(9000);
        fixture.segments.push(over);
    })
    .await;
    assert_eq!(
        skipped(&scene.name().await),
        TeachingSkip::OverlappingSpeech
    );
    assert_eq!((scene.corrections().await, scene.examples().await), (1, 0));

    // Audio already verified as someone else.
    let scene = Scene::new().await;
    scene
        .service
        .enroll(EnrollSpeakerInput {
            profile_id: scene.other.clone(),
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms: 1200,
            end_ms: 5600,
            confirmed: true,
        })
        .await
        .unwrap();
    assert_eq!(
        skipped(&scene.name().await),
        TeachingSkip::VerifiedForSomeoneElse
    );
    assert_eq!(scene.examples().await, 1);
}

#[tokio::test]
async fn a_turn_changed_since_it_was_shown_saves_nothing() {
    let scene = Scene::new().await;
    let stale = scene.shown().await;
    scene.correct("text", None, Some("Edited meanwhile")).await;
    assert!(matches!(
        scene.service.assign_and_teach(scene.input(stale)).await,
        Err(AssignSpeakerError::Conflict(_))
    ));

    // The source changed after the turn was shown.
    let stale = scene.shown().await;
    let pool = open_existing(&scene.tmp.path().join("test.db"))
        .await
        .unwrap();
    sqlx::query("UPDATE tracks SET data=json_set(data,'$.duration_ms',9000)")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        scene.service.assign_and_teach(scene.input(stale)).await,
        Err(AssignSpeakerError::Conflict(_))
    ));
    assert_eq!((scene.corrections().await, scene.examples().await), (1, 0));
}

#[tokio::test]
async fn a_failed_extraction_keeps_the_label_and_retries_without_naming_again() {
    let scene = Scene::new().await;
    *scene.engine.fail.lock().unwrap() = true;
    let result = scene.name().await;
    let retry = retry_of(&result);
    assert_eq!((scene.corrections().await, scene.examples().await), (1, 0));
    assert!(matches!(
        scene.service.retry_teaching(&retry).await,
        TeachingOutcome::Retryable { .. }
    ));

    *scene.engine.fail.lock().unwrap() = false;
    // A text edit leaves the decision standing.
    scene.correct("text", None, Some("New words")).await;
    assert!(matches!(
        scene.service.retry_teaching(&retry).await,
        TeachingOutcome::Saved(_)
    ));
    assert!(matches!(
        scene.service.retry_teaching(&retry).await,
        TeachingOutcome::AlreadyPresent(_)
    ));
    assert_eq!((scene.corrections().await, scene.examples().await), (2, 1));
}

#[tokio::test]
async fn a_retry_never_applies_to_a_different_decision() {
    let scene = Scene::new().await;
    *scene.engine.fail.lock().unwrap() = true;
    let retry = retry_of(&scene.name().await);
    *scene.engine.fail.lock().unwrap() = false;
    scene.correct("assign", Some(&scene.other), None).await;
    // Even the same person again is a different decision.
    scene.correct("assign", Some(&scene.person), None).await;
    assert!(matches!(
        scene.service.retry_teaching(&retry).await,
        TeachingOutcome::Skipped(TeachingSkip::AssignmentChanged)
    ));
    assert_eq!(scene.examples().await, 0);
}

#[tokio::test]
async fn a_later_same_person_decision_blocks_a_retry_even_after_undo() {
    let scene = Scene::new().await;
    *scene.engine.fail.lock().unwrap() = true;
    let retry = retry_of(&scene.name().await);
    *scene.engine.fail.lock().unwrap() = false;
    scene.correct("assign", Some(&scene.person), None).await;
    scene.service.undo(TURN).await.unwrap();
    assert!(matches!(
        scene.service.retry_teaching(&retry).await,
        TeachingOutcome::Skipped(TeachingSkip::AssignmentChanged)
    ));
    assert_eq!((scene.corrections().await, scene.examples().await), (3, 0));
    assert_eq!(*scene.engine.calls.lock().unwrap(), 1);
}

#[tokio::test]
async fn text_edits_and_unrelated_decisions_keep_a_single_retry() {
    let scene = Scene::with(|fixture| {
        let mut elsewhere = fixture.segments[0].clone();
        elsewhere.id = "elsewhere".into();
        elsewhere.ordinal = 1;
        elsewhere.start_ms = Some(9000);
        elsewhere.end_ms = Some(10_000);
        fixture.segments.push(elsewhere);
    })
    .await;
    *scene.engine.fail.lock().unwrap() = true;
    let retry = retry_of(&scene.name().await);
    *scene.engine.fail.lock().unwrap() = false;
    scene.correct("text", None, Some("New words")).await;
    scene.service.undo(TURN).await.unwrap();
    scene
        .service
        .correct(CorrectSegmentInput {
            segment_id: "elsewhere".into(),
            profile_id: Some(scene.other.clone()),
            text: None,
            action: "assign".into(),
        })
        .await
        .unwrap();
    scene.service.undo("elsewhere").await.unwrap();
    assert!(matches!(
        scene.service.retry_teaching(&retry).await,
        TeachingOutcome::Saved(_)
    ));
    assert_eq!(scene.examples().await, 1);
}

#[tokio::test]
async fn a_same_person_decision_during_extraction_is_refused_by_the_writer() {
    let scene = Scene::new().await;
    let result = scene
        .name_during(async || {
            scene.correct("assign", Some(&scene.person), None).await;
            scene.service.undo(TURN).await.unwrap();
        })
        .await;
    assert_eq!(scene.examples().await, 0);
    assert!(matches!(result.teaching, TeachingOutcome::Retryable { .. }));
    assert!(matches!(
        scene.service.retry_teaching(&retry_of(&result)).await,
        TeachingOutcome::Skipped(TeachingSkip::AssignmentChanged)
    ));
    assert_eq!((scene.corrections().await, scene.examples().await), (3, 0));
}

#[tokio::test]
async fn a_reassignment_during_extraction_teaches_nothing() {
    let scene = Scene::new().await;
    let result = scene
        .name_during(async || {
            scene.correct("assign", Some(&scene.other), None).await;
        })
        .await;
    let retry = retry_of(&result);
    assert_eq!(scene.examples().await, 0);
    assert!(matches!(
        scene.service.retry_teaching(&retry).await,
        TeachingOutcome::Skipped(TeachingSkip::AssignmentChanged)
    ));
}

#[tokio::test]
async fn overlap_published_during_extraction_teaches_nothing() {
    let scene = Scene::new().await;
    let result = scene
        .name_during(async || scene.detect(&["a", "b"]).await)
        .await;
    let retry = retry_of(&result);
    assert_eq!(scene.examples().await, 0);
    assert!(matches!(
        scene.service.retry_teaching(&retry).await,
        TeachingOutcome::Skipped(TeachingSkip::SeveralVoices)
    ));
}

/// A microphone recorded alongside the turn's source.
fn second_source(offset_ms: Option<i64>) -> impl FnOnce(&mut ImportBundle) {
    move |fixture| {
        let mut second = fixture.tracks[0].clone();
        second.id = "second".into();
        second.kind = TrackKind::Microphone;
        second.start_offset_ms = offset_ms;
        fixture.tracks.push(second);
    }
}

fn voice(start_ms: i64, end_ms: i64, track: &str) -> serde_json::Value {
    json!([{"start_ms":start_ms,"end_ms":end_ms,"speaker":"a","track_id":track}])
}

#[tokio::test]
async fn unusable_detection_on_another_source_keeps_the_label_and_teaches_nothing() {
    for (offset_ms, intervals) in [
        // Unreadable, outside the source, naming another source, and on a
        // source that has no place on the meeting clock.
        (Some(2800), json!("damaged")),
        (Some(2800), voice(9000, 90_000, "second")),
        (Some(2800), voice(9000, 10_000, "track")),
        (None, voice(9000, 10_000, "second")),
    ] {
        let scene = Scene::with(second_source(offset_ms)).await;
        scene.detect_second(intervals.clone()).await;
        let result = scene.name().await;
        assert_eq!(
            skipped(&result),
            TeachingSkip::OtherSourceUnverifiable,
            "{intervals}"
        );
        assert_eq!((scene.corrections().await, scene.examples().await), (1, 0));
        assert_eq!(*scene.engine.calls.lock().unwrap(), 0);
    }

    // Readable detection elsewhere in time does not block teaching.
    let scene = Scene::with(second_source(Some(2800))).await;
    scene.detect_second(voice(9000, 10_000, "second")).await;
    assert!(matches!(
        scene.name().await.teaching,
        TeachingOutcome::Saved(_)
    ));
}

#[tokio::test]
async fn damage_published_during_extraction_is_caught_by_the_final_writer() {
    let scene = Scene::with(second_source(Some(2800))).await;
    let result = scene
        .name_during(async || scene.detect_second(json!("damaged")).await)
        .await;
    let TeachingOutcome::Retryable { reason, .. } = &result.teaching else {
        panic!("{:?}", result.teaching)
    };
    assert!(
        reason.contains(TeachingSkip::OtherSourceUnverifiable.explanation()),
        "{reason}"
    );
    assert_eq!((scene.corrections().await, scene.examples().await), (1, 0));
    assert!(matches!(
        scene.service.retry_teaching(&retry_of(&result)).await,
        TeachingOutcome::Skipped(TeachingSkip::OtherSourceUnverifiable)
    ));
}
