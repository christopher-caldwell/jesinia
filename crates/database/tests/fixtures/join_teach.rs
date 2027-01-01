//! Short turns picked together teaching as one example. Synthetic only.
use super::*;

/// Two 2-second turns half a second apart: 1200–5700 on the source.
const PAIR: [(&str, i64, i64); 2] = [(TURN, 4000, 6000), ("next", 6500, 8500)];

/// Turns on one source, all covered by one detected voice.
async fn short_scene(turns: &[(&str, i64, i64)], change: impl FnOnce(&mut ImportBundle)) -> Scene {
    Scene::with(|fixture| {
        fixture.tracks[0].duration_ms = Some(60_000);
        let first = fixture.segments[0].clone();
        fixture.segments = turns
            .iter()
            .enumerate()
            .map(|(ordinal, (id, start, end))| TranscriptSegment {
                id: (*id).into(),
                ordinal,
                start_ms: Some(*start),
                end_ms: Some(*end),
                ..first.clone()
            })
            .collect();
        change(fixture);
    })
    .await
}

async fn detected(turns: &[(&str, i64, i64)]) -> Scene {
    let scene = short_scene(turns, |_| {}).await;
    scene
        .publish("detection", "track", voice(3000, 60_000, "track"))
        .await;
    scene
}

async fn run(scene: &Scene, ids: &[&str]) -> AssignAndTeachBatchResult {
    let input = picked(scene, ids).await;
    scene.service.assign_and_teach_batch(input).await.unwrap()
}

/// Run the pair, and make `change` while the joined audio is being extracted.
async fn run_during(
    scene: &Scene,
    change: impl AsyncFnOnce(Arc<AtomicBool>),
) -> AssignAndTeachBatchResult {
    let pause = Arc::new(Pause::default());
    *scene.engine.pause.lock().unwrap() = Some(pause.clone());
    let input = picked(scene, &[TURN, "next"]).await;
    let cancel = input.cancel.clone();
    let service = scene.service.clone();
    let running = tokio::spawn(async move { service.assign_and_teach_batch(input).await });
    tokio::time::timeout(Duration::from_secs(10), pause.entered.notified())
        .await
        .expect("extraction started");
    change(cancel).await;
    pause.resume.notify_one();
    running.await.unwrap().unwrap()
}

fn teaching(result: &AssignAndTeachBatchResult, segment: &str) -> TeachingOutcome {
    named(
        result
            .rows
            .iter()
            .find(|row| row.segment_id == segment)
            .unwrap(),
    )
    .teaching
    .clone()
}

fn retry_for(result: &AssignAndTeachBatchResult, segment: &str) -> TeachingRetry {
    match teaching(result, segment) {
        TeachingOutcome::Retryable { retry, .. } => *retry,
        other => panic!("{segment}: {other:?}"),
    }
}

fn saved_id(outcome: TeachingOutcome) -> String {
    match outcome {
        TeachingOutcome::Saved(example) => example.id,
        other => panic!("{other:?}"),
    }
}

async fn links(scene: &Scene) -> Vec<String> {
    let pool = open_existing(&scene.tmp.path().join("test.db"))
        .await
        .unwrap();
    sqlx::query_scalar("SELECT segment_id FROM voice_example_sources ORDER BY segment_id")
        .fetch_all(&pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn adjacent_short_turns_teach_one_shared_example() {
    let scene = detected(&[PAIR[0], PAIR[1], ("last", 9000, 10_000)]).await;
    // The order picked does not matter.
    let result = run(&scene, &["last", TURN, "next"]).await;
    let example = saved_id(teaching(&result, TURN));
    for segment in ["next", "last"] {
        assert_eq!(saved_id(teaching(&result, segment)), example);
    }
    assert_eq!(result.joined.len(), 1);
    assert_eq!(result.joined[0].segment_ids, [TURN, "next", "last"]);
    assert!(!result.cancelled());
    let saved = scene.store.examples(None).await.unwrap();
    assert_eq!(
        (saved.len(), saved[0].start_ms, saved[0].end_ms),
        (1, 1200, 7200)
    );
    assert_eq!(
        links(&scene).await,
        ["last", "next", TURN].map(String::from)
    );
    assert_eq!(*scene.engine.calls.lock().unwrap(), 1);

    // Naming them again finds the same audio.
    let again = run(&scene, &[TURN, "next", "last"]).await;
    assert!(matches!(
        teaching(&again, "next"),
        TeachingOutcome::AlreadyPresent(found) if found.id == example
    ));
    assert_eq!(scene.examples().await, 1);

    scene.service.undo("next").await.unwrap();
    scene.service.undo("next").await.unwrap();
    assert_eq!(scene.examples().await, 0);
}

#[tokio::test]
async fn a_pause_with_no_detected_voice_between_same_speaker_turns_still_joins() {
    let scene = short_scene(&PAIR, |_| {}).await;
    scene
        .publish(
            "detection",
            "track",
            json!([
                {"start_ms":4000,"end_ms":6000,"speaker":"a","track_id":"track"},
                {"start_ms":6500,"end_ms":8500,"speaker":"a","track_id":"track"}
            ]),
        )
        .await;
    let result = run(&scene, &[TURN, "next"]).await;
    let example = saved_id(teaching(&result, TURN));
    assert_eq!(saved_id(teaching(&result, "next")), example);
    assert_eq!(result.joined.len(), 1);
    assert_eq!(result.joined[0].segment_ids, [TURN, "next"]);
    assert_eq!(links(&scene).await, ["next", TURN].map(String::from));
}

#[tokio::test]
async fn a_join_never_runs_past_thirty_seconds() {
    let ids: Vec<String> = (0..11).map(|i| format!("turn-{i:02}")).collect();
    let turns: Vec<(&str, i64, i64)> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let start = 4000 + i as i64 * 2900;
            (id.as_str(), start, start + 2900)
        })
        .collect();
    let scene = detected(&turns).await;
    let all: Vec<&str> = ids.iter().map(String::as_str).collect();
    let result = run(&scene, &all).await;
    assert_eq!(result.joined.len(), 1);
    assert_eq!(result.joined[0].segment_ids, ids[..10]);
    assert!(matches!(
        teaching(&result, "turn-10"),
        TeachingOutcome::Skipped(TeachingSkip::TooShort)
    ));
    let saved = scene.store.examples(None).await.unwrap();
    assert_eq!(saved[0].end_ms - saved[0].start_ms, 29_000);
}

async fn assert_not_joined(scene: &Scene, case: &str) {
    let result = run(scene, &[TURN, "next"]).await;
    for segment in [TURN, "next"] {
        assert!(
            matches!(
                teaching(&result, segment),
                TeachingOutcome::Skipped(TeachingSkip::TooShort)
            ),
            "{case}: {:?}",
            teaching(&result, segment)
        );
    }
    assert!(result.joined.is_empty(), "{case}");
    assert_eq!(total_named(scene).await, 2, "{case}");
    assert_eq!(*scene.engine.calls.lock().unwrap(), 0, "{case}");
}

async fn total_named(scene: &Scene) -> usize {
    named_count(scene, &[TURN, "next"]).await
}

async fn named_count(scene: &Scene, ids: &[&str]) -> usize {
    let mut total = 0;
    for id in ids {
        total += scene.store.corrections(id).await.unwrap().len();
    }
    total
}

#[tokio::test]
async fn interruptions_and_unproven_audio_are_never_joined() {
    // Someone else's transcribed turn, on this source or a phone caller's.
    for track in ["track", "second"] {
        let scene = short_scene(&PAIR, |fixture| {
            second_source(Some(2800))(fixture);
            let mut between = fixture.segments[0].clone();
            between.id = "between".into();
            between.ordinal = 2;
            between.track_id = Some(track.into());
            between.start_ms = Some(6100);
            between.end_ms = Some(6400);
            fixture.segments.push(between);
        })
        .await;
        scene
            .publish("detection", "track", voice(3000, 60_000, "track"))
            .await;
        assert_not_joined(&scene, track).await;
    }

    // A turn of the same source nobody picked, and a long silence.
    let scene = detected(&[PAIR[0], ("unpicked", 6100, 6400), PAIR[1]]).await;
    assert_not_joined(&scene, "unpicked turn").await;
    let scene = detected(&[PAIR[0], ("next", 7100, 9100)]).await;
    assert_not_joined(&scene, "gap").await;

    // A caller heard only by speaker detection, and unusable detection there.
    for (case, intervals) in [
        ("untranscribed caller", voice(6100, 6400, "second")),
        ("damaged caller detection", json!("damaged")),
    ] {
        let scene = short_scene(&PAIR, second_source(Some(2800))).await;
        scene
            .publish("detection", "track", voice(3000, 60_000, "track"))
            .await;
        scene.detect_second(intervals).await;
        assert_not_joined(&scene, case).await;
    }

    // This source's detection: absent, damaged, partial, or a second voice in
    // the silence between.
    let mixed = json!([
        {"start_ms":3000,"end_ms":10000,"speaker":"a","track_id":"track"},
        {"start_ms":6100,"end_ms":6400,"speaker":"b","track_id":"track"}
    ]);
    for (case, intervals) in [
        ("none", None),
        ("damaged", Some(json!("damaged"))),
        ("partial", Some(voice(3000, 6200, "track"))),
        ("second voice", Some(mixed)),
    ] {
        let scene = short_scene(&PAIR, |_| {}).await;
        if let Some(intervals) = intervals {
            scene.publish("detection", "track", intervals).await;
        }
        assert_not_joined(&scene, case).await;
    }

    // Audio already verified as someone else.
    let scene = detected(&PAIR).await;
    scene
        .service
        .enroll(EnrollSpeakerInput {
            profile_id: scene.other.clone(),
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms: 3000,
            end_ms: 6000,
            confirmed: true,
        })
        .await
        .unwrap();
    *scene.engine.calls.lock().unwrap() = 0;
    assert_not_joined(&scene, "someone else").await;
}

#[tokio::test]
async fn untimed_other_turns_skip_a_join_only_when_overlap_cannot_be_ruled_out() {
    async fn blocked(
        second_offset: Option<Option<i64>>,
        track: Option<&str>,
        evidence: serde_json::Value,
    ) {
        let scene = short_scene(&PAIR, |fixture| {
            if let Some(offset) = second_offset {
                second_source(offset)(fixture);
            }
            let mut untimed = fixture.segments[0].clone();
            untimed.id = "untimed".into();
            untimed.ordinal = 2;
            untimed.track_id = track.map(str::to_owned);
            untimed.start_ms = None;
            untimed.end_ms = None;
            untimed.evidence = evidence;
            fixture.segments.push(untimed);
        })
        .await;
        scene
            .publish("detection", "track", voice(3000, 60_000, "track"))
            .await;
        assert_not_joined(&scene, "untimed other turn").await;
    }

    // No source to locate, a source without local bounds, local bounds that
    // overlap, and an unaligned other source that cannot be placed in time.
    blocked(None, None, json!({"timing_space":"unknown"})).await;
    blocked(None, Some("track"), json!({})).await;
    blocked(
        None,
        Some("track"),
        json!({
            "local_start_ms":2000,
            "local_end_ms":3000,
            "timing_space":"track_local_only"
        }),
    )
    .await;
    blocked(
        Some(None),
        Some("second"),
        json!({
            "local_start_ms":1000,
            "local_end_ms":2000,
            "timing_space":"track_local_only"
        }),
    )
    .await;

    // Reliable local bounds away from the joined interval do not block other
    // untimed rows on this source or an aligned source.
    let scene = short_scene(&PAIR, |fixture| {
        second_source(Some(2800))(fixture);
        for (id, track, local_start, local_end) in [
            ("untimed-same", "track", 20_000, 21_000),
            ("untimed-other", "second", 30_000, 31_000),
        ] {
            let mut untimed = fixture.segments[0].clone();
            untimed.id = id.into();
            untimed.ordinal = fixture.segments.len();
            untimed.track_id = Some(track.into());
            untimed.start_ms = None;
            untimed.end_ms = None;
            untimed.evidence = json!({
                "local_start_ms":local_start,
                "local_end_ms":local_end,
                "timing_space":"track_local_only"
            });
            fixture.segments.push(untimed);
        }
    })
    .await;
    scene
        .publish("detection", "track", voice(3000, 60_000, "track"))
        .await;
    let result = run(&scene, &[TURN, "next"]).await;
    let example = saved_id(teaching(&result, TURN));
    assert_eq!(saved_id(teaching(&result, "next")), example);
    assert_eq!(scene.examples().await, 1);
    assert_eq!(links(&scene).await, ["next", TURN].map(String::from));
}

#[tokio::test]
async fn a_failed_join_keeps_both_names_and_either_row_can_retry_it() {
    let scene = detected(&PAIR).await;
    *scene.engine.fail.lock().unwrap() = true;
    let result = run(&scene, &[TURN, "next"]).await;
    assert!(!result.cancelled());
    assert_eq!((total_named(&scene).await, scene.examples().await), (2, 0));
    let (first, second) = (retry_for(&result, TURN), retry_for(&result, "next"));
    *scene.engine.fail.lock().unwrap() = false;
    let example = saved_id(scene.service.retry_teaching(&second).await);
    assert!(matches!(
        scene.service.retry_teaching(&first).await,
        TeachingOutcome::AlreadyPresent(found) if found.id == example
    ));
    assert_eq!((total_named(&scene).await, scene.examples().await), (2, 1));
    assert_eq!(links(&scene).await.len(), 2);
}

#[tokio::test]
async fn a_later_same_person_decision_on_another_contributor_blocks_a_joined_retry() {
    let scene = detected(&PAIR).await;
    *scene.engine.fail.lock().unwrap() = true;
    let result = run(&scene, &[TURN, "next"]).await;
    *scene.engine.fail.lock().unwrap() = false;
    scene
        .service
        .correct(CorrectSegmentInput {
            segment_id: "next".into(),
            profile_id: Some(scene.person.clone()),
            text: None,
            action: "assign".into(),
        })
        .await
        .unwrap();
    scene.service.undo("next").await.unwrap();
    assert!(matches!(
        scene
            .service
            .retry_teaching(&retry_for(&result, TURN))
            .await,
        TeachingOutcome::Skipped(TeachingSkip::AssignmentChanged)
    ));
    assert_eq!(scene.examples().await, 0);
    assert_eq!(total_named(&scene).await, 4);
}

#[tokio::test]
async fn a_same_person_decision_during_joined_extraction_is_refused_by_the_writer() {
    let scene = detected(&PAIR).await;
    let result = run_during(&scene, async |_| {
        scene
            .service
            .correct(CorrectSegmentInput {
                segment_id: "next".into(),
                profile_id: Some(scene.person.clone()),
                text: None,
                action: "assign".into(),
            })
            .await
            .unwrap();
        scene.service.undo("next").await.unwrap();
    })
    .await;
    assert_eq!(scene.examples().await, 0);
    assert!(matches!(
        teaching(&result, TURN),
        TeachingOutcome::Retryable { .. }
    ));
    assert!(matches!(
        scene
            .service
            .retry_teaching(&retry_for(&result, TURN))
            .await,
        TeachingOutcome::Skipped(TeachingSkip::AssignmentChanged)
    ));
    assert_eq!(scene.examples().await, 0);
}

#[tokio::test]
async fn text_edits_and_unrelated_decisions_keep_a_joined_retry() {
    let scene = detected(&[PAIR[0], PAIR[1], ("last", 9000, 10_000)]).await;
    *scene.engine.fail.lock().unwrap() = true;
    let result = run(&scene, &[TURN, "next"]).await;
    *scene.engine.fail.lock().unwrap() = false;
    scene
        .service
        .correct(CorrectSegmentInput {
            segment_id: "next".into(),
            profile_id: None,
            text: Some("New words".into()),
            action: "text".into(),
        })
        .await
        .unwrap();
    scene.service.undo("next").await.unwrap();
    scene
        .service
        .correct(CorrectSegmentInput {
            segment_id: "last".into(),
            profile_id: Some(scene.other.clone()),
            text: None,
            action: "assign".into(),
        })
        .await
        .unwrap();
    scene.service.undo("last").await.unwrap();
    let example = saved_id(
        scene
            .service
            .retry_teaching(&retry_for(&result, TURN))
            .await,
    );
    assert_eq!(scene.examples().await, 1);
    assert_eq!(links(&scene).await, ["next", TURN].map(String::from));
    assert_eq!(scene.store.examples(None).await.unwrap()[0].id, example);
}

#[tokio::test]
async fn join_read_failures_keep_names_and_retry_only_adjacent_groups() {
    for failure in ["detail", "examples"] {
        let scene = detected(&[PAIR[0], PAIR[1], ("far", 20_000, 22_000)]).await;
        let raw_error = match failure {
            "detail" => {
                scene.faults.fail_detail_at(4);
                "synthetic detail read failure"
            }
            _ => {
                scene.faults.fail_examples_at(1);
                "synthetic examples read failure"
            }
        };
        let result = run(&scene, &["far", TURN, "next"]).await;
        let ids = [TURN, "next", "far"];
        assert_eq!(named_count(&scene, &ids).await, 3, "{failure}");
        assert_eq!(scene.examples().await, 0, "{failure}");
        assert_eq!(*scene.engine.calls.lock().unwrap(), 0, "{failure}");
        assert!(result.joined.is_empty(), "{failure}");
        for segment in [TURN, "next"] {
            match teaching(&result, segment) {
                TeachingOutcome::Retryable { reason, .. } => {
                    assert!(reason.contains("Retry teaching"), "{failure}: {reason}");
                    assert!(!reason.contains(raw_error), "{failure}: {reason}");
                    assert!(!reason.contains("persistence"), "{failure}: {reason}");
                }
                other => panic!("{failure}: {segment}: {other:?}"),
            }
        }
        assert!(
            matches!(
                teaching(&result, "far"),
                TeachingOutcome::Skipped(TeachingSkip::TooShort)
            ),
            "{failure}"
        );

        let example = saved_id(
            scene
                .service
                .retry_teaching(&retry_for(&result, TURN))
                .await,
        );
        assert_eq!(named_count(&scene, &ids).await, 3, "{failure}");
        assert_eq!(scene.examples().await, 1, "{failure}");
        assert_eq!(
            links(&scene).await,
            ["next", TURN].map(String::from),
            "{failure}"
        );
        assert!(matches!(
            scene
                .service
                .retry_teaching(&retry_for(&result, "next"))
                .await,
            TeachingOutcome::AlreadyPresent(found) if found.id == example
        ));
        assert_eq!(named_count(&scene, &ids).await, 3, "{failure}");
        assert_eq!(scene.examples().await, 1, "{failure}");
    }

    // Two adjacent turns whose whole span is under three seconds are definitely
    // too short, so they keep the original skip and offer no retry.
    let scene = detected(&[("tiny-a", 4_000, 4_800), ("tiny-b", 5_000, 5_800)]).await;
    scene.faults.fail_detail_at(3);
    let result = run(&scene, &["tiny-a", "tiny-b"]).await;
    for segment in ["tiny-a", "tiny-b"] {
        assert!(
            matches!(
                teaching(&result, segment),
                TeachingOutcome::Skipped(TeachingSkip::TooShort)
            ),
            "{segment}"
        );
    }
    assert_eq!(named_count(&scene, &["tiny-a", "tiny-b"]).await, 2);
    assert_eq!(scene.examples().await, 0);

    // A retry after the read failure still checks the saved decisions.
    let scene = detected(&PAIR).await;
    scene.faults.fail_detail_at(3);
    let result = run(&scene, &[TURN, "next"]).await;
    scene
        .service
        .correct(CorrectSegmentInput {
            segment_id: "next".into(),
            profile_id: Some(scene.other.clone()),
            text: None,
            action: "assign".into(),
        })
        .await
        .unwrap();
    assert!(matches!(
        scene
            .service
            .retry_teaching(&retry_for(&result, TURN))
            .await,
        TeachingOutcome::Skipped(TeachingSkip::AssignmentChanged)
    ));
    assert_eq!(scene.examples().await, 0);
}

#[tokio::test]
async fn edits_and_undo_during_extraction_save_no_joined_example() {
    for action in ["reassign", "undo"] {
        let scene = detected(&PAIR).await;
        let result = run_during(&scene, async |_| {
            if action == "undo" {
                scene.service.undo("next").await.unwrap();
            } else {
                scene
                    .service
                    .correct(CorrectSegmentInput {
                        segment_id: "next".into(),
                        profile_id: Some(scene.other.clone()),
                        text: None,
                        action: "assign".into(),
                    })
                    .await
                    .unwrap();
            }
        })
        .await;
        assert_eq!(scene.examples().await, 0, "{action}");
        assert!(matches!(
            scene
                .service
                .retry_teaching(&retry_for(&result, TURN))
                .await,
            TeachingOutcome::Skipped(TeachingSkip::AssignmentChanged)
        ));
    }

    // A caller detected meanwhile.
    let scene = short_scene(&PAIR, second_source(Some(2800))).await;
    scene
        .publish("detection", "track", voice(3000, 60_000, "track"))
        .await;
    let result = run_during(&scene, async |_| {
        scene.detect_second(voice(6100, 6400, "second")).await;
    })
    .await;
    assert_eq!(scene.examples().await, 0);
    assert!(matches!(
        scene
            .service
            .retry_teaching(&retry_for(&result, TURN))
            .await,
        TeachingOutcome::Skipped(TeachingSkip::OverlappingSpeech)
    ));

    // The audio file replaced meanwhile.
    let scene = detected(&PAIR).await;
    let result = run_during(&scene, async |_| {
        std::fs::write(scene.tmp.path().join("synthetic.audio"), b"other audio").unwrap();
    })
    .await;
    assert_eq!(scene.examples().await, 0);
    retry_for(&result, "next");

    // A text edit is not a change of speaker.
    let scene = detected(&PAIR).await;
    let result = run_during(&scene, async |_| {
        scene
            .service
            .correct(CorrectSegmentInput {
                segment_id: "next".into(),
                profile_id: None,
                text: Some("New words".into()),
                action: "text".into(),
            })
            .await
            .unwrap();
    })
    .await;
    saved_id(teaching(&result, TURN));
}

#[tokio::test]
async fn cancelling_a_join_saves_nothing_until_it_is_retried() {
    let scene = detected(&PAIR).await;
    let result = run_during(&scene, async |cancel| {
        cancel.store(true, Ordering::SeqCst);
    })
    .await;
    assert!(result.cancelled());
    assert!(result.joined[0].stopped);
    assert_eq!((total_named(&scene).await, scene.examples().await), (2, 0));
    saved_id(
        scene
            .service
            .retry_teaching(&retry_for(&result, TURN))
            .await,
    );
    assert_eq!(links(&scene).await.len(), 2);
}
