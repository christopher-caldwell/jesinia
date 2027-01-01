//! One example resting on two turns. Synthetic audio bytes and vectors only.
use super::*;
use jesinia_domain::corrections::speaker_decision;
use std::borrow::Cow;

const BOTH: [&str; 2] = [TURN, SECOND];

impl Scene {
    async fn assigned() -> Self {
        let scene = Self::new().await;
        for turn in BOTH {
            scene.assign(turn, &scene.person).await;
        }
        scene
    }

    /// The two turns as one already extracted example.
    async fn joined(&self, turns: &[&str]) -> LinkedExample {
        let detail = self.store.detail("r").await.unwrap().unwrap();
        LinkedExample {
            example: jesinia_domain::VoiceExample {
                id: "joined".into(),
                profile_id: self.person.clone(),
                recording_id: "r".into(),
                track_id: "track".into(),
                // 4000–12500 on the meeting clock.
                start_ms: 1200,
                end_ms: 9700,
                model: "first".into(),
                revision: "1".into(),
                capture_domain: "system".into(),
                vector: vec![1., 0.],
                verified_at: "fixture".into(),
            },
            track: detail.tracks[0].clone(),
            turns: turns
                .iter()
                .map(|turn| ExampleSource {
                    segment_id: (*turn).into(),
                    decision_id: speaker_decision(turn, &detail.corrections)
                        .unwrap()
                        .id
                        .clone(),
                })
                .collect(),
        }
    }

    async fn join(&self) -> LinkedSave {
        let write = self.joined(&BOTH).await;
        self.store.save_linked_example(&write).await.unwrap()
    }

    /// An earlier hand verification of audio outside both turns.
    async fn unrelated(&self) -> String {
        let mut example = self.joined(&[]).await.example;
        example.id = "unrelated".into();
        example.profile_id = self.other.clone();
        (example.start_ms, example.end_ms) = (0, 1000);
        self.store.enroll(&example).await.unwrap();
        example.id
    }

    /// Every saved example in full.
    async fn records(&self) -> serde_json::Value {
        json!(self.store.examples(None).await.unwrap())
    }

    async fn refused(&self, write: &LinkedExample) -> LinkedExampleError {
        let before = self.saved().await;
        let error = self.store.save_linked_example(write).await.unwrap_err();
        assert_eq!(self.saved().await, before);
        error
    }
}

/// An example with both contributors, as `saved` reports it.
fn rows(id: &str) -> Vec<(String, Option<String>)> {
    [SECOND, TURN]
        .map(|turn| (id.to_owned(), Some(turn.to_owned())))
        .to_vec()
}

#[tokio::test]
async fn changing_either_contributor_retires_the_joined_example_only() {
    for turn in BOTH {
        for action in ["assign", "unknown", "reject", "undo"] {
            let scene = Scene::assigned().await;
            let unrelated = scene.unrelated().await;
            assert!(matches!(scene.join().await, LinkedSave::Saved(_)));
            match action {
                "undo" => {
                    scene.service.undo(turn).await.unwrap();
                }
                "assign" => scene.assign(turn, &scene.other).await,
                _ => scene.correct(turn, action, None, None).await,
            }
            assert_eq!(scene.saved().await, [(unrelated, None)], "{turn} {action}");
        }
    }
}

#[tokio::test]
async fn text_edits_reopening_and_restating_keep_it_and_nothing_revives_it() {
    let scene = Scene::assigned().await;
    let write = scene.joined(&BOTH).await;
    scene.join().await;
    let linked = rows("joined");
    assert_eq!(scene.saved().await, linked);

    let reopened = SqliteStore::new(
        open_existing(&scene.tmp.path().join("test.db"))
            .await
            .unwrap(),
    );
    assert_eq!(reopened.examples(None).await.unwrap().len(), 1);

    scene.correct(SECOND, "text", None, Some("New words")).await;
    scene.service.undo(SECOND).await.unwrap();
    scene.assign(TURN, &scene.person).await;
    assert_eq!(scene.saved().await, linked);

    scene.assign(SECOND, &scene.other).await;
    assert!(scene.saved().await.is_empty());
    // A write reviewed before the change saves nothing now.
    assert!(matches!(
        scene.refused(&write).await,
        LinkedExampleError::Conflict(_)
    ));
    // Restoring the assignment restores no evidence.
    scene.service.undo(SECOND).await.unwrap();
    assert!(scene.saved().await.is_empty());
}

#[tokio::test]
async fn a_later_same_person_decision_blocks_a_stale_joined_write_even_after_undo() {
    for turn in BOTH {
        let scene = Scene::assigned().await;
        let write = scene.joined(&BOTH).await;
        scene.assign(turn, &scene.person).await;
        scene.service.undo(turn).await.unwrap();
        assert!(
            matches!(scene.refused(&write).await, LinkedExampleError::Conflict(_)),
            "{turn}"
        );
        assert!(scene.saved().await.is_empty(), "{turn}");
    }

    // Text edits and their undo leave the reviewed decisions standing.
    let scene = Scene::assigned().await;
    let write = scene.joined(&BOTH).await;
    scene.correct(SECOND, "text", None, Some("New words")).await;
    scene.service.undo(SECOND).await.unwrap();
    assert!(matches!(
        scene.store.save_linked_example(&write).await.unwrap(),
        LinkedSave::Saved(_)
    ));
    assert_eq!(scene.saved().await, rows("joined"));
}

#[tokio::test]
async fn duplicates_and_hand_verification_never_take_each_other_over() {
    let scene = Scene::assigned().await;
    scene.join().await;
    let mut again = scene.joined(&BOTH).await;
    again.example.id = "another-id".into();
    again.example.verified_at = "later".into();
    assert!(matches!(
        scene.store.save_linked_example(&again).await.unwrap(),
        LinkedSave::AlreadyPresent(found) if found.id == "joined"
    ));
    assert_eq!(scene.saved().await, rows("joined"));

    // Verifying the same audio by hand makes it independent of both turns.
    let by_hand = scene
        .service
        .enroll(EnrollSpeakerInput {
            profile_id: scene.person.clone(),
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms: 1200,
            end_ms: 9700,
            confirmed: true,
        })
        .await
        .unwrap()
        .id;
    assert_eq!(by_hand, "joined");
    scene.correct(TURN, "unknown", None, None).await;
    assert_eq!(scene.saved().await, [(by_hand.clone(), None)]);

    // A later joined write leaves the hand verification as it is.
    scene.assign(TURN, &scene.person).await;
    assert!(matches!(
        scene.join().await,
        LinkedSave::AlreadyPresent(found) if found.id == by_hand
    ));
    scene.correct(SECOND, "unknown", None, None).await;
    assert_eq!(scene.saved().await, [(by_hand, None)]);
}

#[tokio::test]
async fn rebuilt_vectors_carry_both_contributors() {
    let scene = Scene::assigned().await;
    scene.join().await;
    *scene.model.lock().unwrap() = "second";
    let rebuilt = scene.service.rebuild_example("joined").await.unwrap().id;
    let mut expected = [rows("joined"), rows(&rebuilt)].concat();
    expected.sort();
    assert_eq!(scene.saved().await, expected);
    scene.correct(SECOND, "unknown", None, None).await;
    assert!(scene.saved().await.is_empty());
}

#[tokio::test]
async fn stale_or_unsuitable_writes_save_nothing() {
    let scene = Scene::assigned().await;
    let good = scene.joined(&BOTH).await;

    let mut one = good.clone();
    one.turns.truncate(1);
    let mut repeated = good.clone();
    repeated.turns[1] = repeated.turns[0].clone();
    for write in [one, repeated] {
        assert!(matches!(
            scene.refused(&write).await,
            LinkedExampleError::InvalidInput(_)
        ));
    }
    let mut outside = good.clone();
    outside.example.end_ms = 9000;
    let mut old_decision = good.clone();
    old_decision.turns[1].decision_id = "earlier".into();
    let mut someone_else = good.clone();
    someone_else.example.profile_id = scene.other.clone();
    let mut moved = good.clone();
    moved.track.duration_ms = Some(9999);
    for write in [outside, old_decision, someone_else, moved] {
        assert!(matches!(
            scene.refused(&write).await,
            LinkedExampleError::Conflict(_)
        ));
    }

    // A failure while linking takes the example with it.
    let pool = open_existing(&scene.tmp.path().join("test.db"))
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse_second BEFORE INSERT ON voice_example_sources \
         WHEN NEW.segment_id='second' BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(matches!(
        scene.refused(&good).await,
        LinkedExampleError::Persistence(_)
    ));
    assert!(scene.saved().await.is_empty());
}

#[tokio::test]
async fn a_taken_id_is_a_conflict_unless_it_is_the_very_same_example() {
    let scene = Scene::assigned().await;
    let write = scene.joined(&BOTH).await;
    scene.join().await;
    let held = scene.records().await;
    assert!(matches!(
        scene.store.save_linked_example(&write).await.unwrap(),
        LinkedSave::AlreadyPresent(found) if found.id == "joined"
    ));

    // Every other identity under the same ID, with the same timestamp.
    let mut interval = write.clone();
    interval.example.end_ms = 9800;
    let mut model = write.clone();
    model.example.model = "second".into();
    let mut revision = write.clone();
    revision.example.revision = "2".into();
    for changed in [interval, model, revision] {
        assert_eq!(changed.example.verified_at, "fixture");
        assert!(matches!(
            scene.refused(&changed).await,
            LinkedExampleError::Conflict(_)
        ));
    }
    assert_eq!(scene.records().await, held);
    assert_eq!(scene.saved().await, rows("joined"));

    // An unrelated clip holding the ID is neither reported nor linked.
    let scene = Scene::assigned().await;
    let mut unrelated = scene.joined(&[]).await.example;
    unrelated.profile_id = scene.other.clone();
    (unrelated.start_ms, unrelated.end_ms) = (0, 1000);
    scene.store.enroll(&unrelated).await.unwrap();
    assert!(matches!(
        scene.refused(&scene.joined(&BOTH).await).await,
        LinkedExampleError::Conflict(_)
    ));
    assert_eq!(scene.saved().await, [("joined".into(), None)]);
    assert_eq!(scene.records().await, json!([unrelated]));
}

#[tokio::test]
async fn audio_past_the_source_or_removed_on_purpose_is_refused() {
    let scene = Scene::assigned().await;
    // The source lasts 10 seconds.
    let mut past = scene.joined(&BOTH).await;
    past.example.end_ms = 10_001;
    assert!(matches!(
        scene.refused(&past).await,
        LinkedExampleError::Conflict(_)
    ));

    let pool = open_existing(&scene.tmp.path().join("test.db"))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE tracks SET data=json_set(data,'$.available',json('false'),'$.path','',\
         '$.provenance.intentional_removal_plan_id','plan')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let removed = scene.joined(&BOTH).await;
    assert_eq!(removed.track.intentional_removal_plan_id(), Some("plan"));
    assert!(matches!(
        scene.refused(&removed).await,
        LinkedExampleError::Conflict(_)
    ));
}

#[tokio::test]
async fn upgrading_keeps_single_turn_records_and_their_retirement() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("old.db");
    jesinia_database::create_empty(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    sqlx::migrate::Migrator {
        migrations: Cow::Owned(
            sqlx::migrate!("./migrations")
                .iter()
                .filter(|migration| migration.version <= 31)
                .cloned()
                .collect(),
        ),
        ..sqlx::migrate::Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    for sql in [
        "INSERT INTO speaker_profiles(id,name,created_at) VALUES('p','Synthetic','now')",
        "INSERT INTO voice_examples(id,profile_id,data,source_segment_id,source_decision_id) \
         VALUES('taught','p','{}','turn','decision')",
        "INSERT INTO voice_examples(id,profile_id,data) VALUES('manual','p','{}')",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    pool.close().await;
    jesinia_database::migrate(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    let links: Vec<(String, String, String)> =
        sqlx::query_as("SELECT example_id,segment_id,decision_id FROM voice_example_sources")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(links, [("taught".into(), "turn".into(), "decision".into())]);
    let examples: Vec<String> = sqlx::query_scalar("SELECT id FROM voice_examples ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(examples, ["manual", "taught"]);
    // Removing an example takes its contributors with it.
    sqlx::query("DELETE FROM voice_examples WHERE id='taught'")
        .execute(&pool)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM voice_example_sources")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}
