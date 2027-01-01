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
#[tokio::test]
async fn eligibility_links_ignore_only_links_retired_by_reassignment() {
    let scene = Scene::new().await;
    scene.assign(TURN, &scene.person).await;
    let linked = scene.teach(TURN, &scene.person).await;
    let links = scene.service.example_audio_links("r").await.unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].id, linked);
    assert_eq!(links[0].profile_id, scene.person);
    assert_eq!(links[0].recording_id, "r");
    assert_eq!(links[0].track_id, "track");
    assert_eq!((links[0].start_ms, links[0].end_ms), (1200, 5600));
    assert_eq!(links[0].contributors, [TURN.to_owned()]);

    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let profiles = scene.service.profiles().await.unwrap();
    let snapshot = EligibilitySnapshot::new(
        &detail,
        &profiles,
        &links,
        EligibilitySetup {
            voice_model_ready: true,
        },
    );
    assert_eq!(
        snapshot.reassignment(&scene.other, TURN),
        SpeakerEligibility::Allowed
    );
    scene.assign(TURN, &scene.other).await;
    assert!(scene.saved().await.is_empty());
    assert!(
        scene
            .service
            .example_audio_links("r")
            .await
            .unwrap()
            .is_empty()
    );

    // An independent example is not retired by reassignment, so it still blocks.
    let scene = Scene::new().await;
    let hand = scene.enroll_by_hand(&scene.person).await;
    let links = scene.service.example_audio_links("r").await.unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].id, hand);
    assert!(links[0].contributors.is_empty());
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let profiles = scene.service.profiles().await.unwrap();
    let snapshot = EligibilitySnapshot::new(
        &detail,
        &profiles,
        &links,
        EligibilitySetup {
            voice_model_ready: true,
        },
    );
    assert_eq!(
        snapshot.reassignment(&scene.other, TURN),
        SpeakerEligibility::Blocked(EligibilityReason::VerifiedForSomeoneElse)
    );
    scene.assign(TURN, &scene.other).await;
    assert_eq!(scene.saved().await, [(hand, None)]);
    assert_eq!(
        scene.service.example_audio_links("r").await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn eligibility_links_refresh_after_corrections_and_undo() {
    let scene = Scene::new().await;
    scene.assign(TURN, &scene.person).await;
    scene.teach(TURN, &scene.person).await;
    let original = scene.service.example_audio_links("r").await.unwrap();
    assert_eq!(original.len(), 1);

    scene.correct(TURN, "text", None, Some("New words")).await;
    assert_eq!(
        scene.service.example_audio_links("r").await.unwrap(),
        original
    );
    scene.service.undo(TURN).await.unwrap();
    assert_eq!(
        scene.service.example_audio_links("r").await.unwrap(),
        original
    );

    scene.assign(TURN, &scene.other).await;
    assert!(scene.saved().await.is_empty());
    assert!(
        scene
            .service
            .example_audio_links("r")
            .await
            .unwrap()
            .is_empty()
    );
    scene.service.undo(TURN).await.unwrap();
    assert!(scene.saved().await.is_empty());
    assert!(
        scene
            .service
            .example_audio_links("r")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn eligibility_links_carry_joined_and_rebuilt_contributors() {
    let scene = Scene::new().await;
    scene.assign(TURN, &scene.person).await;
    scene.assign(SECOND, &scene.person).await;
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let decision = |id: &str| {
        jesinia_domain::corrections::speaker_decision(id, &detail.corrections)
            .unwrap()
            .id
            .clone()
    };
    let write = LinkedExample {
        example: jesinia_domain::VoiceExample {
            id: "joined".into(),
            profile_id: scene.person.clone(),
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms: 1200,
            end_ms: 9700,
            model: "first".into(),
            revision: "1".into(),
            capture_domain: "system".into(),
            vector: vec![1., 0.],
            verified_at: "fixture".into(),
        },
        track: detail.tracks[0].clone(),
        turns: [TURN, SECOND]
            .map(|turn| ExampleSource {
                segment_id: turn.into(),
                decision_id: decision(turn),
            })
            .to_vec(),
    };
    assert!(matches!(
        scene.store.save_linked_example(&write).await.unwrap(),
        LinkedSave::Saved(_)
    ));
    *scene.model.lock().unwrap() = "second";
    let rebuilt = scene.service.rebuild_example("joined").await.unwrap().id;
    assert_ne!(rebuilt, "joined");

    let links = scene.service.example_audio_links("r").await.unwrap();
    assert_eq!(links.len(), 2);
    for link in &links {
        assert_eq!(link.profile_id, scene.person);
        assert_eq!((link.start_ms, link.end_ms), (1200, 9700));
        assert_eq!(link.contributors, [SECOND.to_owned(), TURN.to_owned()]);
    }
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let profiles = scene.service.profiles().await.unwrap();
    let snapshot = EligibilitySnapshot::new(
        &detail,
        &profiles,
        &links,
        EligibilitySetup {
            voice_model_ready: true,
        },
    );
    assert_eq!(
        snapshot.reassignment(&scene.other, TURN),
        SpeakerEligibility::Allowed
    );
    scene.assign(TURN, &scene.other).await;
    assert!(scene.saved().await.is_empty());
    assert!(
        scene
            .service
            .example_audio_links("r")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn eligibility_links_are_recording_scoped_and_handle_inconsistent_provenance() {
    let scene = Scene::new().await;
    let hand = scene.enroll_by_hand(&scene.person).await;
    let mut other = bundle();
    other.recording.id = "other".into();
    other.recording.source_key = "original:other".into();
    other.tracks[0].id = "other-track".into();
    other.tracks[0].recording_id = "other".into();
    other.segments[0].id = "other-segment".into();
    other.segments[0].recording_id = "other".into();
    other.segments[0].run_id = "import:other".into();
    other.segments[0].track_id = Some("other-track".into());
    scene.store.import(&other).await.unwrap();
    scene
        .store
        .enroll(&jesinia_domain::VoiceExample {
            id: "other-example".into(),
            profile_id: scene.other.clone(),
            recording_id: "other".into(),
            track_id: "other-track".into(),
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
    let own = scene.service.example_audio_links("r").await.unwrap();
    assert_eq!(
        own.iter().map(|link| link.id.as_str()).collect::<Vec<_>>(),
        [hand.as_str()]
    );
    let theirs = scene.service.example_audio_links("other").await.unwrap();
    assert_eq!(theirs.len(), 1);
    assert_eq!(theirs[0].id, "other-example");

    // A missing declared recording id still follows the valid track on this recording.
    let pool = open_existing(&scene.tmp.path().join("test.db"))
        .await
        .unwrap();
    sqlx::query("UPDATE voice_examples SET data=json_remove(data,'$.recording_id') WHERE id=?1")
        .bind(&hand)
        .execute(&pool)
        .await
        .unwrap();
    let links = scene.service.example_audio_links("r").await.unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].id, hand);
    assert_eq!(links[0].recording_id, "r");

    // Missing and other-recording contributor links are not active for this
    // recording, so they cannot make reassignment ignore this independent example.
    for segment in ["missing-segment", "other-segment"] {
        sqlx::query(
            "INSERT INTO voice_example_sources(example_id,segment_id,decision_id) \
             VALUES(?1,?2,'bogus-decision')",
        )
        .bind(&hand)
        .bind(segment)
        .execute(&pool)
        .await
        .unwrap();
    }
    let links = scene.service.example_audio_links("r").await.unwrap();
    assert_eq!(links.len(), 1);
    assert!(links[0].contributors.is_empty());
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    let profiles = scene.service.profiles().await.unwrap();
    let snapshot = EligibilitySnapshot::new(
        &detail,
        &profiles,
        &links,
        EligibilitySetup {
            voice_model_ready: true,
        },
    );
    assert_eq!(
        snapshot.reassignment(&scene.other, TURN),
        SpeakerEligibility::Blocked(EligibilityReason::VerifiedForSomeoneElse)
    );
    scene.assign(TURN, &scene.other).await;
    assert!(
        scene
            .service
            .example_audio_links("r")
            .await
            .unwrap()
            .iter()
            .any(|link| link.id == hand)
    );

    // Malformed example placement metadata fails closed instead of disappearing.
    let broken = json!({
        "id": "broken",
        "profile_id": scene.person.clone(),
        "recording_id": "r",
        "track_id": "missing-track",
        "start_ms": 0,
        "end_ms": 4000,
        "model": "first",
        "revision": "1",
        "capture_domain": "system",
        "vector": [1.0],
        "verified_at": "fixture"
    })
    .to_string();
    sqlx::query("INSERT INTO voice_examples(id,profile_id,data) VALUES('broken',?1,?2)")
        .bind(&scene.person)
        .bind(broken)
        .execute(&pool)
        .await
        .unwrap();
    assert!(scene.store.example_audio_links("r").await.is_err());
}

#[tokio::test]
async fn eligibility_links_query_uses_indexed_ids_and_direct_joins() {
    use sqlx::Row;
    let scene = Scene::new().await;
    scene.assign(TURN, &scene.person).await;
    let taught = scene.teach(TURN, &scene.person).await;
    let pool = open_existing(&scene.tmp.path().join("test.db"))
        .await
        .unwrap();

    // Hundreds of unrelated recordings make planner cardinality representative.
    let mut seed = pool.begin().await.unwrap();
    for index in 0..500 {
        let recording = format!("seed-recording-{index}");
        let track = format!("seed-track-{index}");
        let segment = format!("seed-segment-{index}");
        let example = format!("seed-example-{index}");
        let decision = format!("seed-decision-{index}");
        let track_data = json!({"id":track.as_str(),"recording_id":recording.as_str()}).to_string();
        let example_data = json!({
            "id": example.as_str(),
            "profile_id": scene.person.as_str(),
            "recording_id": recording.as_str(),
            "track_id": track.as_str(),
            "start_ms": 0,
            "end_ms": 4000,
            "model": "first",
            "revision": "1",
            "capture_domain": "system",
            "vector": [1.0],
            "verified_at": "fixture"
        })
        .to_string();
        sqlx::query(
            "INSERT INTO recordings(id,source_key,source_kind,source_title,title_override,\
             created_at,duration_ms,metadata,original) VALUES(?1,?2,'meeting',?3,NULL,\
             'now',10000,'{}','{}')",
        )
        .bind(&recording)
        .bind(format!("source-{recording}"))
        .bind(format!("Seed {index}"))
        .execute(&mut *seed)
        .await
        .unwrap();
        sqlx::query("INSERT INTO tracks(id,recording_id,data) VALUES(?1,?2,?3)")
            .bind(&track)
            .bind(&recording)
            .bind(&track_data)
            .execute(&mut *seed)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO segments(id,recording_id,run_id,start_ms,ordinal,data) \
                     VALUES(?1,?2,'seed-run',0,0,'{}')",
        )
        .bind(&segment)
        .bind(&recording)
        .execute(&mut *seed)
        .await
        .unwrap();
        sqlx::query("INSERT INTO voice_examples(id,profile_id,data) VALUES(?1,?2,?3)")
            .bind(&example)
            .bind(&scene.person)
            .bind(&example_data)
            .execute(&mut *seed)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO voice_example_sources(example_id,segment_id,decision_id) \
             VALUES(?1,?2,?3)",
        )
        .bind(&example)
        .bind(&segment)
        .bind(&decision)
        .execute(&mut *seed)
        .await
        .unwrap();
    }
    seed.commit().await.unwrap();
    sqlx::query("ANALYZE").execute(&pool).await.unwrap();

    let links = scene.service.example_audio_links("r").await.unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].id, taught);
    assert_eq!(links[0].profile_id, scene.person);
    assert_eq!((links[0].start_ms, links[0].end_ms), (1200, 5600));
    assert_eq!(links[0].contributors, [TURN.to_owned()]);
    let seeded = scene
        .service
        .example_audio_links("seed-recording-42")
        .await
        .unwrap();
    assert_eq!(seeded.len(), 1);
    assert_eq!(seeded[0].id, "seed-example-42");
    assert_eq!(seeded[0].contributors, ["seed-segment-42".to_owned()]);

    let query = include_str!("../../src/speakers/example_audio_links.sql");
    let plan: Vec<String> = sqlx::query(&format!("EXPLAIN QUERY PLAN {query}"))
        .bind("r")
        .map(|row| row.get("detail"))
        .fetch_all(&pool)
        .await
        .unwrap();
    let joined = plan.join("\n");
    for index in ["voice_examples_track_ref", "voice_examples_recording_ref"] {
        assert!(
            plan.iter()
                .any(|line| line.contains("SEARCH") && line.contains(index)),
            "missing {index}\n{joined}"
        );
    }
    for table in [
        "voice_examples",
        "example",
        "voice_example_sources",
        "source",
        "segments",
        "segment",
    ] {
        assert!(
            !plan
                .iter()
                .any(|line| line.contains(&format!("SCAN {table}"))),
            "full scan of {table}\n{joined}"
        );
    }
}

#[path = "joined_sources.rs"]
mod joined;
