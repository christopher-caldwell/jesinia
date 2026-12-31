//! Evidence taught from one transcript turn lasts only while that turn stays
//! attributed to the same person. Synthetic audio bytes and vectors only.
use super::*;
use jesinia_application::source_labels::*;
use jesinia_application::speakers::*;
use jesinia_domain::recognition::MatchPolicy;
use jesinia_domain::source_labels::SourceLabelTarget;
use std::sync::{Arc, Mutex};

/// Reports whichever synthetic model the test has chosen.
struct NamedEngine(Arc<Mutex<&'static str>>);

#[async_trait::async_trait]
impl jesinia_application::processing::VoiceEmbeddings for NamedEngine {
    async fn embed(
        &self,
        _: &jesinia_application::processing::EmbeddingRequest,
    ) -> Result<
        jesinia_application::processing::EmbeddingOutput,
        jesinia_application::CapabilityError,
    > {
        Ok(jesinia_application::processing::EmbeddingOutput {
            model: (*self.0.lock().unwrap()).into(),
            revision: "1".into(),
            vector: vec![1., 0.],
            metrics: json!({"mock":true}),
        })
    }
}

struct Scene {
    tmp: tempfile::TempDir,
    store: Arc<SqliteStore>,
    service: SpeakerService,
    model: Arc<Mutex<&'static str>>,
    person: String,
    other: String,
}

const TURN: &str = "segment";
const SECOND: &str = "second";

impl Scene {
    async fn new() -> Self {
        let (tmp, store) = database().await;
        let mut fixture = bundle();
        let audio = tmp.path().join("synthetic.audio");
        std::fs::write(&audio, b"synthetic owned audio").unwrap();
        fixture.tracks[0].available = true;
        fixture.tracks[0].path = audio.to_string_lossy().into_owned();
        fixture.segments[0].track_id = Some("track".into());
        fixture.segments[0].start_ms = Some(4000);
        fixture.segments[0].end_ms = Some(8400);
        let mut second = fixture.segments[0].clone();
        second.id = SECOND.into();
        second.ordinal = 1;
        second.start_ms = Some(8800);
        second.end_ms = Some(12500);
        fixture.segments.push(second);
        store.import(&fixture).await.unwrap();
        let store = Arc::new(store);
        let model = Arc::new(Mutex::new("first"));
        let service = SpeakerService::new(
            store.clone(),
            store.clone(),
            store.clone(),
            Arc::new(NamedEngine(model.clone())),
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
            model,
            person,
            other,
        }
    }

    async fn correct(&self, turn: &str, action: &str, profile: Option<&str>, text: Option<&str>) {
        self.service
            .correct(CorrectSegmentInput {
                segment_id: turn.into(),
                profile_id: profile.map(str::to_owned),
                text: text.map(str::to_owned),
                action: action.into(),
            })
            .await
            .unwrap();
    }

    async fn assign(&self, turn: &str, profile: &str) {
        self.correct(turn, "assign", Some(profile), None).await;
    }

    async fn reviewed(&self, turn: &str, profile: &str) -> TeachSpeakerTurnInput {
        let detail = self.store.detail("r").await.unwrap().unwrap();
        let segment = detail.segments.iter().find(|s| s.id == turn).unwrap();
        TeachSpeakerTurnInput {
            segment_id: turn.into(),
            profile_id: profile.into(),
            clip: detail.reviewed_voice_clip(segment).unwrap(),
            confirmed: true,
        }
    }

    async fn teach(&self, turn: &str, profile: &str) -> String {
        let input = self.reviewed(turn, profile).await;
        self.service.teach_turn(input).await.unwrap().id
    }

    /// The same interval as `TURN`, verified by hand.
    async fn enroll_by_hand(&self, profile: &str) -> String {
        self.service
            .enroll(EnrollSpeakerInput {
                profile_id: profile.into(),
                recording_id: "r".into(),
                track_id: "track".into(),
                start_ms: 1200,
                end_ms: 5600,
                confirmed: true,
            })
            .await
            .unwrap()
            .id
    }

    /// Saved example IDs with the turn each rests on.
    async fn saved(&self) -> Vec<(String, Option<String>)> {
        let pool = open_existing(&self.tmp.path().join("test.db"))
            .await
            .unwrap();
        sqlx::query_as(
            "SELECT e.id, s.segment_id FROM voice_examples e \
             LEFT JOIN voice_example_sources s ON s.example_id=e.id ORDER BY e.id, s.segment_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
    }

    async fn ids(&self) -> Vec<String> {
        self.saved().await.into_iter().map(|(id, _)| id).collect()
    }
}

#[tokio::test]
async fn a_taught_turn_keeps_its_evidence_until_the_attribution_is_removed() {
    let scene = Scene::new().await;
    scene.assign(TURN, &scene.person).await;
    let example = scene.teach(TURN, &scene.person).await;
    let linked = vec![(example.clone(), Some(TURN.to_owned()))];
    assert_eq!(scene.saved().await, linked);

    // The link is durable.
    let reopened = SqliteStore::new(
        open_existing(&scene.tmp.path().join("test.db"))
            .await
            .unwrap(),
    );
    assert_eq!(reopened.examples(None).await.unwrap().len(), 1);

    // Text, its undo, restating the person and other turns leave it alone.
    scene.correct(TURN, "text", None, Some("New words")).await;
    scene.service.undo(TURN).await.unwrap();
    scene.assign(TURN, &scene.person).await;
    scene.assign(SECOND, &scene.other).await;
    scene.correct(SECOND, "unknown", None, None).await;
    assert_eq!(scene.saved().await, linked);

    scene.assign(TURN, &scene.other).await;
    assert!(scene.saved().await.is_empty());
    assert!(reopened.example_counts().await.unwrap().is_empty());

    // Restoring the assignment restores no evidence until it is taught again.
    scene.service.undo(TURN).await.unwrap();
    assert!(scene.saved().await.is_empty());
    assert_eq!(scene.teach(TURN, &scene.person).await, example);
    assert_eq!(scene.teach(TURN, &scene.person).await, example);
    assert_eq!(scene.saved().await, linked);
}

#[tokio::test]
async fn unknown_and_undo_retire_only_the_linked_evidence() {
    let scene = Scene::new().await;
    // Saved the way earlier libraries hold them, with no source.
    scene
        .store
        .enroll(&jesinia_domain::VoiceExample {
            id: "legacy".into(),
            profile_id: scene.person.clone(),
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms: 0,
            end_ms: 4000,
            model: "first".into(),
            revision: "1".into(),
            capture_domain: "system".into(),
            vector: vec![1.],
            verified_at: "fixture".into(),
        })
        .await
        .unwrap();
    for action in ["unknown", "reject", "undo"] {
        scene.assign(TURN, &scene.person).await;
        scene.teach(TURN, &scene.person).await;
        assert_eq!(scene.ids().await.len(), 2, "{action}");
        if action == "undo" {
            scene.service.undo(TURN).await.unwrap();
        } else {
            scene.correct(TURN, action, None, None).await;
        }
        assert_eq!(scene.ids().await, ["legacy"], "{action}");
    }
}

#[tokio::test]
async fn teaching_never_takes_over_a_hand_verified_clip() {
    let scene = Scene::new().await;
    scene.assign(TURN, &scene.person).await;
    let by_hand = scene.enroll_by_hand(&scene.person).await;
    assert_eq!(scene.teach(TURN, &scene.person).await, by_hand);
    scene.correct(TURN, "unknown", None, None).await;
    assert_eq!(scene.saved().await, [(by_hand, None)]);
}

#[tokio::test]
async fn verifying_a_taught_clip_by_hand_makes_it_independent() {
    let scene = Scene::new().await;
    scene.assign(TURN, &scene.person).await;
    let taught = scene.teach(TURN, &scene.person).await;
    assert_eq!(scene.enroll_by_hand(&scene.person).await, taught);
    scene.correct(TURN, "unknown", None, None).await;
    assert_eq!(scene.saved().await, [(taught, None)]);
}

#[tokio::test]
async fn a_rebuilt_vector_follows_the_verification_it_copies() {
    let scene = Scene::new().await;
    scene.assign(TURN, &scene.person).await;
    let taught = scene.teach(TURN, &scene.person).await;
    *scene.model.lock().unwrap() = "second";
    let rebuilt = scene.service.rebuild_example(&taught).await.unwrap().id;
    assert_ne!(rebuilt, taught);
    assert!(
        scene
            .saved()
            .await
            .iter()
            .all(|(_, turn)| turn.as_deref() == Some(TURN))
    );
    scene.correct(TURN, "unknown", None, None).await;
    assert!(scene.saved().await.is_empty());
}

#[tokio::test]
async fn stale_and_failed_corrections_leave_the_evidence_and_history_alone() {
    let scene = Scene::new().await;
    scene.assign(TURN, &scene.person).await;
    let example = scene.teach(TURN, &scene.person).await;
    let stale = Correction {
        id: "stale".into(),
        segment_id: TURN.into(),
        profile_id: None,
        replacement_text: None,
        action: "unknown".into(),
        created_at: "now".into(),
        batch: None,
    };
    assert!(!scene.store.correct(&stale, 0, None).await.unwrap());
    assert_eq!(scene.ids().await, std::slice::from_ref(&example));

    let pool = open_existing(&scene.tmp.path().join("test.db"))
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse_retirement BEFORE DELETE ON voice_examples \
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(scene.service.undo(TURN).await.is_err());
    assert_eq!(scene.store.corrections(TURN).await.unwrap().len(), 1);
    assert_eq!(scene.ids().await, [example]);

    sqlx::query("DROP TRIGGER refuse_retirement")
        .execute(&pool)
        .await
        .unwrap();
    scene.service.undo(TURN).await.unwrap();
    assert!(scene.ids().await.is_empty());
}

#[tokio::test]
async fn undoing_a_source_label_retires_what_it_taught() {
    let scene = Scene::new().await;
    let labels = SourceLabelService::new(
        scene.store.clone(),
        scene.store.clone(),
        scene.store.clone(),
    );
    let preview = labels
        .preview(PreviewSourceLabelInput {
            recording_id: "r".into(),
            track_id: "track".into(),
            target: SourceLabelTarget::Person {
                profile_id: scene.person.clone(),
                confirmed_voices: Default::default(),
            },
            scope: SourceLabelScope::Turns([TURN.to_owned()].into()),
            exceptions: vec![],
        })
        .await
        .unwrap();
    let batch = labels
        .apply(ApplySourceLabelInput {
            request: preview.request,
            review_revision: preview.review_revision,
            confirmed: true,
        })
        .await
        .unwrap();
    assert!(scene.saved().await.is_empty(), "a label teaches nothing");
    scene.teach(TURN, &scene.person).await;
    let review = labels.review_undo("r", &batch.batch_id).await.unwrap();
    labels
        .undo(UndoSourceLabelInput {
            recording_id: "r".into(),
            batch_id: batch.batch_id,
            review_revision: review.review_revision,
            confirmed: true,
        })
        .await
        .unwrap();
    assert!(scene.saved().await.is_empty());
}

#[tokio::test]
async fn undoing_a_suggestion_decision_retires_what_it_taught() {
    let scene = Scene::new().await;
    scene
        .store
        .save_suggestion(&SpeakerSuggestion {
            recognition: None,
            reference_fingerprint: None,
            source_model: None,
            id: "comparison".into(),
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms: 0,
            end_ms: 6000,
            model: "first".into(),
            revision: "1".into(),
            policy: MatchPolicy {
                minimum_score: 0.9,
                minimum_margin: 0.1,
                minimum_examples: 1,
            },
            decision: jesinia_domain::recognition::IdentityDecision {
                suggested_profile: Some(scene.person.clone()),
                candidates: vec![],
                reason: "synthetic".into(),
                reference_scoring: Default::default(),
            },
            created_at: "2026-01-01".into(),
            resolutions: vec![],
        })
        .await
        .unwrap();
    let decide = async |action: &str| {
        let review = scene.service.review_suggestion("comparison").await.unwrap();
        scene
            .service
            .resolve_suggestion(ResolveSuggestionInput {
                id: "comparison".into(),
                review_revision: review.review_revision,
                action: action.into(),
                segment_id: (action == "accept").then(|| TURN.into()),
                profile_id: None,
            })
            .await
            .unwrap();
    };
    decide("accept").await;
    scene.teach(TURN, &scene.person).await;
    decide("undo").await;
    assert!(scene.saved().await.is_empty());
}
#[path = "joined_sources.rs"]
mod joined;
