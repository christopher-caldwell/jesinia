//! Naming several picked turns at once. Synthetic audio bytes and vectors only.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[path = "join_teach.rs"]
mod joins;

/// Turns of 4.4 seconds apart from "short", which is too short to teach.
const TURNS: [(&str, i64, i64); 4] = [
    (TURN, 4000, 8400),
    ("short", 9000, 10_000),
    ("third", 11_000, 15_400),
    ("fourth", 16_000, 20_400),
];

async fn scene() -> Scene {
    Scene::with(|fixture| {
        fixture.tracks[0].duration_ms = Some(60_000);
        let first = fixture.segments[0].clone();
        fixture.segments = TURNS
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
    })
    .await
}

async fn picked(scene: &Scene, ids: &[&str]) -> AssignAndTeachBatchInput {
    let detail = scene.store.detail("r").await.unwrap().unwrap();
    AssignAndTeachBatchInput {
        turns: ids
            .iter()
            .map(|id| detail.reviewed_turn(id).unwrap())
            .collect(),
        profile_id: scene.person.clone(),
        confirmed: true,
        cancel: Arc::default(),
    }
}

fn named(row: &BatchTurn) -> &AssignAndTeachResult {
    match &row.outcome {
        BatchTurnOutcome::Named(result) => result,
        other => panic!("{} was not named: {other:?}", row.segment_id),
    }
}

async fn total_corrections(scene: &Scene) -> usize {
    let mut total = 0;
    for (id, ..) in TURNS {
        total += scene.store.corrections(id).await.unwrap().len();
    }
    total
}

#[tokio::test]
async fn invalid_picks_are_rejected_before_anything_is_saved() {
    let scene = scene().await;
    let mut duplicate = picked(&scene, &[TURN, "third", TURN]).await;
    assert!(matches!(
        scene
            .service
            .assign_and_teach_batch(duplicate.clone())
            .await,
        Err(BatchAssignError::DuplicateTurn(id)) if id == TURN
    ));
    duplicate.turns.truncate(1);

    let mut elsewhere = bundle();
    elsewhere.recording.id = "other".into();
    elsewhere.recording.source_key = "original:other".into();
    elsewhere.tracks[0].id = "other-track".into();
    elsewhere.tracks[0].recording_id = "other".into();
    elsewhere.segments[0].id = "other-segment".into();
    elsewhere.segments[0].recording_id = "other".into();
    elsewhere.segments[0].run_id = "import:other".into();
    scene.store.import(&elsewhere).await.unwrap();
    let mut mixed = duplicate.clone();
    let detail = scene.store.detail("other").await.unwrap().unwrap();
    mixed
        .turns
        .push(detail.reviewed_turn("other-segment").unwrap());
    assert!(matches!(
        scene.service.assign_and_teach_batch(mixed).await,
        Err(BatchAssignError::MixedRecordings(_))
    ));

    let mut input = duplicate.clone();
    input.turns.clear();
    assert!(matches!(
        scene.service.assign_and_teach_batch(input).await,
        Err(BatchAssignError::NoTurns(_))
    ));
    let mut input = duplicate.clone();
    input.confirmed = false;
    assert!(matches!(
        scene.service.assign_and_teach_batch(input).await,
        Err(BatchAssignError::ConfirmationRequired(_))
    ));
    duplicate.profile_id = "nobody".into();
    assert!(matches!(
        scene.service.assign_and_teach_batch(duplicate).await,
        Err(BatchAssignError::NotFound(_))
    ));
    assert_eq!(total_corrections(&scene).await, 0);
    assert_eq!(scene.examples().await, 0);
}

#[tokio::test]
async fn mixed_rows_keep_their_own_outcome_and_retry_and_undo_stay_per_turn() {
    let scene = scene().await;
    let input = picked(&scene, &[TURN, "short", "third", "fourth"]).await;
    // "third" changes after it was picked, and extraction fails for "fourth".
    scene
        .service
        .correct(CorrectSegmentInput {
            segment_id: "third".into(),
            profile_id: None,
            text: Some("Edited meanwhile".into()),
            action: "text".into(),
        })
        .await
        .unwrap();
    *scene.engine.fail_call.lock().unwrap() = Some(2);
    let result = scene.service.assign_and_teach_batch(input).await.unwrap();
    assert!(!result.cancelled());
    let ids: Vec<_> = result.rows.iter().map(|r| r.segment_id.as_str()).collect();
    assert_eq!(ids, [TURN, "short", "third", "fourth"]);
    assert!(matches!(
        named(&result.rows[0]).teaching,
        TeachingOutcome::Saved(_)
    ));
    assert_eq!(skipped(named(&result.rows[1])), TeachingSkip::TooShort);
    assert!(matches!(
        result.rows[2].outcome,
        BatchTurnOutcome::NotSaved(AssignSpeakerError::Conflict(_))
    ));
    let retry = retry_of(named(&result.rows[3]));
    // Three names and the earlier text edit.
    assert_eq!(total_corrections(&scene).await, 4);
    assert_eq!(scene.examples().await, 1);

    assert!(matches!(
        scene.service.retry_teaching(&retry).await,
        TeachingOutcome::Saved(_)
    ));
    assert_eq!(total_corrections(&scene).await, 4);
    assert_eq!(scene.examples().await, 2);

    // Undoing one turn retires only what that turn taught.
    scene.service.undo(TURN).await.unwrap();
    let examples = scene.service.examples(None).await.unwrap();
    assert_eq!(examples.len(), 1);
    assert_eq!(examples[0].start_ms, 16_000 - 2800);
}

#[tokio::test]
async fn cancelling_finishes_the_current_turn_and_starts_no_more() {
    let scene = scene().await;
    let input = picked(&scene, &[TURN, "third", "fourth"]).await;
    let cancel = input.cancel.clone();
    let pause = Arc::new(Pause::default());
    *scene.engine.pause.lock().unwrap() = Some(pause.clone());
    let service = scene.service.clone();
    let running = tokio::spawn(async move { service.assign_and_teach_batch(input).await });
    tokio::time::timeout(Duration::from_secs(10), pause.entered.notified())
        .await
        .expect("extraction started");
    // Only the first turn has been named while its voice is extracted.
    assert_eq!(total_corrections(&scene).await, 1);
    cancel.store(true, Ordering::SeqCst);
    pause.resume.notify_one();
    let result = running.await.unwrap().unwrap();
    assert!(result.cancelled());
    assert!(matches!(
        named(&result.rows[0]).teaching,
        TeachingOutcome::Saved(_)
    ));
    assert!(
        result.rows[1..]
            .iter()
            .all(|row| matches!(row.outcome, BatchTurnOutcome::NotAttempted))
    );
    assert_eq!(total_corrections(&scene).await, 1);
    assert_eq!(scene.examples().await, 1);
    assert_eq!(*scene.engine.calls.lock().unwrap(), 1);

    let mut input = picked(&scene, &["third"]).await;
    input.cancel = Arc::new(AtomicBool::new(true));
    let result = scene.service.assign_and_teach_batch(input).await.unwrap();
    assert!(result.cancelled());
    assert_eq!(total_corrections(&scene).await, 1);
}
