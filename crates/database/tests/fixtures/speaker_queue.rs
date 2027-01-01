//! Durable reviewed speaker decision queue over synthetic transcript rows.
use super::*;
use jesinia_application::RecordingDetail;
use jesinia_application::speakers::{
    CancelSpeakerDecisionOutcome, EnqueueSpeakerDecision, EnqueueSpeakerDecisionOutcome,
    SettleSpeakerDecisionInput, SettleSpeakerDecisionOutcome, SpeakerDecisionEvidence,
    SpeakerDecisionKind, SpeakerDecisionOutcome, SpeakerDecisionQueueQueries,
    SpeakerDecisionQueueStatus, SpeakerDecisionQueueWrites, SuggestionQueueAction,
};
use uuid::Uuid;

fn queue_bundle() -> ImportBundle {
    let mut fixture = bundle();
    fixture.tracks[0].duration_ms = Some(600_000);
    let template = fixture.segments[0].clone();
    fixture.segments = (0..50)
        .flat_map(|i| {
            let template = template.clone();
            ["a", "b"]
                .into_iter()
                .enumerate()
                .map(move |(half, side)| TranscriptSegment {
                    id: format!("row-{i:02}-{side}"),
                    ordinal: i * 2 + half,
                    start_ms: Some(4_000 + (i as i64) * 2_000 + (half as i64) * 500),
                    end_ms: Some(4_400 + (i as i64) * 2_000 + (half as i64) * 500),
                    track_id: Some("track".into()),
                    ..template.clone()
                })
        })
        .collect();
    fixture
}

async fn queue_scene() -> (tempfile::TempDir, std::path::PathBuf, SqliteStore) {
    let (tmp, store) = database().await;
    let path = tmp.path().join("test.db");
    store.import(&queue_bundle()).await.unwrap();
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
    let pool = open_existing(&path).await.unwrap();
    for i in (0..50).filter(|i| i % 3 == 2) {
        sqlx::query(
            "INSERT INTO speaker_suggestions(id, recording_id, data) VALUES (?1, 'r', '{}')",
        )
        .bind(format!("suggestion-{i:02}"))
        .execute(&pool)
        .await
        .unwrap();
    }
    pool.close().await;
    (tmp, path, store)
}

fn decision_item(
    detail: &RecordingDetail,
    i: usize,
    id: &str,
    enqueued_at: &str,
) -> EnqueueSpeakerDecision {
    let a = format!("row-{i:02}-a");
    let b = format!("row-{i:02}-b");
    let (decision, targets, resolution_count) = match i % 3 {
        0 => (
            SpeakerDecisionKind::Individual {
                segment_id: a.clone(),
                profile_id: Some("person".into()),
            },
            vec![a],
            None,
        ),
        1 => (
            SpeakerDecisionKind::SelectedGroup {
                profile_id: "person".into(),
                segment_ids: vec![a.clone(), b.clone()],
            },
            vec![a, b],
            None,
        ),
        _ => (
            SpeakerDecisionKind::Suggestion {
                suggestion_id: format!("suggestion-{i:02}"),
                review_revision: format!("review-{i:02}"),
                action: SuggestionQueueAction::Accept,
                segment_id: Some(a.clone()),
                profile_id: Some("person".into()),
            },
            vec![a],
            Some(0),
        ),
    };
    let evidence = SpeakerDecisionEvidence::review(detail, &targets, resolution_count).unwrap();
    EnqueueSpeakerDecision {
        id: id.into(),
        recording_id: "r".into(),
        decision,
        evidence,
        enqueued_at: enqueued_at.into(),
    }
}

async fn prepare_deletion(pool: &sqlx::SqlitePool, recording: &str, scope: &str) -> String {
    let review = Uuid::new_v4().to_string();
    let operation = Uuid::new_v4().to_string();
    let digest = vec![7_u8; 32];
    sqlx::query(
        "INSERT INTO content_removal_reviews(id,recording_id,scope,library,summary,created_at_ms)
         VALUES (?1,?2,?3,'{}','{}',0)",
    )
    .bind(&review)
    .bind(recording)
    .bind(scope)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO content_removal_review_evidence(review_id,format_version,payload,digest)
         VALUES (?1,1,?2,?3)",
    )
    .bind(&review)
    .bind(vec![1_u8])
    .bind(&digest)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO content_removal_intents(operation_id,review_id,recording_id,review_revision,format_version,reviewed_digest,authorized_at_ms)
         VALUES (?1,?2,?3,0,1,?4,10)",
    )
    .bind(&operation)
    .bind(&review)
    .bind(recording)
    .bind(&digest)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE content_removal_intents SET state='prepared', prepared_at_ms=20 WHERE operation_id=?1")
        .bind(&operation)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO transcript_deletions(operation_id,review_id,recording_id,scope,review_revision,library_identity,started_at_ms)
         VALUES (?1,?2,?3,?4,0,'fixture',20)",
    )
    .bind(&operation)
    .bind(&review)
    .bind(recording)
    .bind(scope)
    .execute(pool)
    .await
    .unwrap();
    operation
}

#[tokio::test]
async fn mixed_speaker_decisions_queue_orders_dedupes_recovers_and_guards_settlement() {
    let (_tmp, path, store) = queue_scene().await;
    let detail = store.detail("r").await.unwrap().unwrap();
    let items: Vec<_> = (0..50)
        .map(|i| {
            decision_item(
                &detail,
                i,
                &format!("decision-{i:02}"),
                &format!("2026-01-01T00:00:{i:02}Z"),
            )
        })
        .collect();

    // One slow decision is claimed while 49 mixed decisions enqueue quickly.
    let EnqueueSpeakerDecisionOutcome::Enqueued(first) =
        store.enqueue_speaker_decision(&items[0]).await.unwrap()
    else {
        panic!("first decision was not enqueued");
    };
    assert_eq!(first.status, SpeakerDecisionQueueStatus::Queued);
    let claimed = store
        .claim_next_speaker_decision("worker-a", "2026-01-01T00:01:00Z")
        .await
        .unwrap()
        .expect("first decision can be claimed");
    assert_eq!(claimed.id, "decision-00");
    assert_eq!(claimed.status, SpeakerDecisionQueueStatus::Claimed);
    assert_eq!(claimed.attempts, 1);
    let first_token = claimed.claim.as_ref().unwrap().token.clone();
    for item in &items[1..] {
        let EnqueueSpeakerDecisionOutcome::Enqueued(entry) =
            store.enqueue_speaker_decision(item).await.unwrap()
        else {
            panic!("{} was not enqueued", item.id);
        };
        assert_eq!(entry.id, item.id);
        assert_eq!(entry.status, SpeakerDecisionQueueStatus::Queued);
    }
    let queue = store.speaker_decision_queue("r").await.unwrap();
    assert_eq!(queue.len(), 50);
    assert_eq!(
        queue
            .iter()
            .filter(|entry| entry.status == SpeakerDecisionQueueStatus::Queued)
            .count(),
        49
    );
    assert_eq!(queue[0].id, "decision-00");
    assert_eq!(queue[0].status, SpeakerDecisionQueueStatus::Claimed);
    let stored_ids: Vec<_> = queue[1..].iter().map(|entry| entry.id.as_str()).collect();
    let expected_ids: Vec<_> = (1..50).map(|i| format!("decision-{i:02}")).collect();
    assert_eq!(
        stored_ids,
        expected_ids.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(
        queue
            .iter()
            .filter(|entry| matches!(entry.decision, SpeakerDecisionKind::Individual { .. }))
            .count(),
        17
    );
    assert_eq!(
        queue
            .iter()
            .filter(|entry| matches!(entry.decision, SpeakerDecisionKind::SelectedGroup { .. }))
            .count(),
        17
    );
    assert_eq!(
        queue
            .iter()
            .filter(|entry| matches!(entry.decision, SpeakerDecisionKind::Suggestion { .. }))
            .count(),
        16
    );

    // Reopening keeps the claimed entry and every queued row in order.
    let reopened = SqliteStore::new(open_existing(&path).await.unwrap());
    assert_eq!(reopened.speaker_decision_queue("r").await.unwrap(), queue);

    // Retrying a queued or claimed decision returns the active entry.
    let mut duplicate = items[1].clone();
    duplicate.id = "decision-01-retry".into();
    duplicate.enqueued_at = "later".into();
    let EnqueueSpeakerDecisionOutcome::Duplicate(existing) =
        reopened.enqueue_speaker_decision(&duplicate).await.unwrap()
    else {
        panic!("queued retry made a duplicate");
    };
    assert_eq!(existing.id, "decision-01");
    let mut revised = items[1].clone();
    revised.id = "decision-01-revised".into();
    revised.evidence.transcript_revision += 1;
    let EnqueueSpeakerDecisionOutcome::Duplicate(existing) =
        reopened.enqueue_speaker_decision(&revised).await.unwrap()
    else {
        panic!("unrelated revision made a duplicate");
    };
    assert_eq!(existing.id, "decision-01");
    let mut claimed_retry = items[0].clone();
    claimed_retry.id = "decision-00-retry".into();
    let EnqueueSpeakerDecisionOutcome::Duplicate(existing) = reopened
        .enqueue_speaker_decision(&claimed_retry)
        .await
        .unwrap()
    else {
        panic!("claimed retry made a duplicate");
    };
    assert_eq!(existing.id, "decision-00");
    assert_eq!(existing.status, SpeakerDecisionQueueStatus::Claimed);
    assert_eq!(
        reopened.speaker_decision_queue("r").await.unwrap().len(),
        50
    );

    // Ordered claim resumes after the already claimed first row.
    let second = reopened
        .claim_next_speaker_decision("worker-b", "2026-01-01T00:02:00Z")
        .await
        .unwrap()
        .expect("second decision claims");
    assert_eq!(second.id, "decision-01");
    assert_eq!(second.status, SpeakerDecisionQueueStatus::Claimed);
    assert_eq!(second.attempts, 1);

    // Restart recovery requeues both claims and invalidates their old tokens.
    assert_eq!(
        reopened.recover_claimed_speaker_decisions().await.unwrap(),
        2
    );
    let recovered = reopened
        .speaker_decision_entry("decision-00")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recovered.status, SpeakerDecisionQueueStatus::Queued);
    assert!(recovered.claim.is_none());
    let old_completion = SettleSpeakerDecisionInput {
        id: "decision-00".into(),
        claim_token: first_token.clone(),
        settled_at: "2026-01-01T00:02:30Z".into(),
        outcome: SpeakerDecisionOutcome::Applied {
            correction_ids: vec!["stale-completion".into()],
            suggestion_resolution_id: None,
        },
    };
    assert_eq!(
        reopened
            .settle_speaker_decision(&old_completion)
            .await
            .unwrap(),
        SettleSpeakerDecisionOutcome::ClaimLost
    );

    let reclaimed = reopened
        .claim_next_speaker_decision("worker-c", "2026-01-01T00:03:00Z")
        .await
        .unwrap()
        .expect("recovered row reclaims first");
    assert_eq!(reclaimed.id, "decision-00");
    assert_eq!(reclaimed.attempts, 2);
    let reclaimed_token = reclaimed.claim.as_ref().unwrap().token.clone();
    assert_ne!(reclaimed_token, first_token);

    // A correction after claim makes the reviewed target stale. Completion is
    // retained as a conflict and never recorded as applied.
    store
        .correct(
            &Correction {
                id: "correction-00".into(),
                segment_id: "row-00-a".into(),
                profile_id: Some("other".into()),
                replacement_text: None,
                action: "assign".into(),
                created_at: "2026-01-01T00:04:00Z".into(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    let stale = reopened
        .settle_speaker_decision(&SettleSpeakerDecisionInput {
            id: "decision-00".into(),
            claim_token: reclaimed_token,
            settled_at: "2026-01-01T00:04:30Z".into(),
            outcome: SpeakerDecisionOutcome::Applied {
                correction_ids: vec!["must-not-apply".into()],
                suggestion_resolution_id: None,
            },
        })
        .await
        .unwrap();
    let SettleSpeakerDecisionOutcome::StaleTarget(stale) = stale else {
        panic!("stale target settled as current");
    };
    assert_eq!(stale.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        stale.outcome,
        Some(SpeakerDecisionOutcome::Conflict { .. })
    ));

    // Cancelling queued work removes it from claim order.
    let CancelSpeakerDecisionOutcome::Cancelled(cancelled) = reopened
        .cancel_speaker_decision("decision-02", "2026-01-01T00:05:00Z")
        .await
        .unwrap()
    else {
        panic!("queued decision did not cancel");
    };
    assert_eq!(cancelled.status, SpeakerDecisionQueueStatus::Cancelled);
    assert_eq!(
        cancelled.cancelled_at.as_deref(),
        Some("2026-01-01T00:05:00Z")
    );
    assert!(matches!(
        reopened
            .cancel_speaker_decision("decision-02", "2026-01-01T00:05:30Z")
            .await
            .unwrap(),
        CancelSpeakerDecisionOutcome::AlreadyCancelled(_)
    ));
    assert!(matches!(
        reopened
            .cancel_speaker_decision("decision-00", "2026-01-01T00:05:30Z")
            .await
            .unwrap(),
        CancelSpeakerDecisionOutcome::AlreadySettled(_)
    ));

    // A claimed decision can also be cancelled; its old completion is refused.
    let claimed_second = reopened
        .claim_next_speaker_decision("worker-d", "2026-01-01T00:06:00Z")
        .await
        .unwrap()
        .expect("decision-01 claims next");
    assert_eq!(claimed_second.id, "decision-01");
    let claimed_second_token = claimed_second.claim.as_ref().unwrap().token.clone();
    let CancelSpeakerDecisionOutcome::Cancelled(cancelled_claimed) = reopened
        .cancel_speaker_decision("decision-01", "2026-01-01T00:06:30Z")
        .await
        .unwrap()
    else {
        panic!("claimed decision did not cancel");
    };
    assert_eq!(
        cancelled_claimed.status,
        SpeakerDecisionQueueStatus::Cancelled
    );
    assert!(cancelled_claimed.claim.is_none());
    assert_eq!(
        reopened
            .settle_speaker_decision(&SettleSpeakerDecisionInput {
                id: "decision-01".into(),
                claim_token: claimed_second_token,
                settled_at: "2026-01-01T00:06:45Z".into(),
                outcome: SpeakerDecisionOutcome::Applied {
                    correction_ids: vec!["cancelled".into()],
                    suggestion_resolution_id: None,
                },
            })
            .await
            .unwrap(),
        SettleSpeakerDecisionOutcome::Cancelled
    );

    // Claim order skips settled and cancelled rows, then a fresh target settles.
    let third = reopened
        .claim_next_speaker_decision("worker-e", "2026-01-01T00:07:00Z")
        .await
        .unwrap()
        .expect("decision-03 claims next");
    assert_eq!(third.id, "decision-03");
    let third_token = third.claim.as_ref().unwrap().token.clone();
    let settled = reopened
        .settle_speaker_decision(&SettleSpeakerDecisionInput {
            id: "decision-03".into(),
            claim_token: third_token,
            settled_at: "2026-01-01T00:07:30Z".into(),
            outcome: SpeakerDecisionOutcome::Applied {
                correction_ids: vec!["correction-03".into()],
                suggestion_resolution_id: None,
            },
        })
        .await
        .unwrap();
    let SettleSpeakerDecisionOutcome::Settled(settled) = settled else {
        panic!("fresh decision did not settle");
    };
    assert_eq!(settled.status, SpeakerDecisionQueueStatus::Settled);
    assert!(matches!(
        settled.outcome,
        Some(SpeakerDecisionOutcome::Applied { .. })
    ));

    // Fresh selected-group and suggestion targets settle through their own
    // reviewed evidence checks.
    let group = reopened
        .claim_next_speaker_decision("worker-e", "2026-01-01T00:08:00Z")
        .await
        .unwrap()
        .expect("decision-04 claims next");
    assert_eq!(group.id, "decision-04");
    let group_token = group.claim.as_ref().unwrap().token.clone();
    let group_settled = reopened
        .settle_speaker_decision(&SettleSpeakerDecisionInput {
            id: "decision-04".into(),
            claim_token: group_token,
            settled_at: "2026-01-01T00:08:30Z".into(),
            outcome: SpeakerDecisionOutcome::Applied {
                correction_ids: vec!["correction-04-a".into(), "correction-04-b".into()],
                suggestion_resolution_id: None,
            },
        })
        .await
        .unwrap();
    assert!(matches!(
        group_settled,
        SettleSpeakerDecisionOutcome::Settled(entry)
            if entry.status == SpeakerDecisionQueueStatus::Settled
    ));
    let suggestion = reopened
        .claim_next_speaker_decision("worker-e", "2026-01-01T00:09:00Z")
        .await
        .unwrap()
        .expect("decision-05 claims next");
    assert_eq!(suggestion.id, "decision-05");
    let suggestion_token = suggestion.claim.as_ref().unwrap().token.clone();
    let suggestion_settled = reopened
        .settle_speaker_decision(&SettleSpeakerDecisionInput {
            id: "decision-05".into(),
            claim_token: suggestion_token,
            settled_at: "2026-01-01T00:09:30Z".into(),
            outcome: SpeakerDecisionOutcome::Applied {
                correction_ids: vec!["correction-05".into()],
                suggestion_resolution_id: Some("resolution-05".into()),
            },
        })
        .await
        .unwrap();
    assert!(matches!(
        suggestion_settled,
        SettleSpeakerDecisionOutcome::Settled(entry)
            if matches!(
                entry.outcome,
                Some(SpeakerDecisionOutcome::Applied {
                    suggestion_resolution_id: Some(_),
                    ..
                })
            )
    ));
}

#[tokio::test]
async fn speaker_decision_queue_retires_with_transcript_and_recording_deletion() {
    let (_tmp, path, store) = queue_scene().await;
    let detail = store.detail("r").await.unwrap().unwrap();
    for i in 0..3 {
        let item = decision_item(
            &detail,
            i,
            &format!("delete-decision-{i}"),
            "2026-01-01T00:00:00Z",
        );
        store.enqueue_speaker_decision(&item).await.unwrap();
    }
    assert_eq!(store.speaker_decision_queue("r").await.unwrap().len(), 3);

    // A prepared transcript deletion blocks new queued work.
    let pool = open_existing(&path).await.unwrap();
    let operation = prepare_deletion(&pool, "r", "transcript_only").await;
    let blocked = decision_item(
        &detail,
        5,
        "blocked-during-deletion",
        "2026-01-01T00:00:30Z",
    );
    assert!(store.enqueue_speaker_decision(&blocked).await.is_err());

    // Completing the transcript-only deletion retires pending queue rows while
    // keeping the recording.
    sqlx::query("UPDATE transcript_deletions SET completed_at_ms=30 WHERE operation_id=?1")
        .bind(&operation)
        .execute(&pool)
        .await
        .unwrap();
    assert!(store.speaker_decision_queue("r").await.unwrap().is_empty());
    let recording: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recordings WHERE id='r'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(recording, 1);

    // Deleting another recording cascades its queued decisions too.
    let mut gone = bundle();
    gone.recording.id = "gone".into();
    gone.recording.source_key = "original:gone".into();
    gone.tracks[0].id = "gone-track".into();
    gone.tracks[0].recording_id = "gone".into();
    gone.segments[0].id = "gone-segment".into();
    gone.segments[0].recording_id = "gone".into();
    gone.segments[0].run_id = "import:gone".into();
    store.import(&gone).await.unwrap();
    let gone_detail = store.detail("gone").await.unwrap().unwrap();
    let gone_item = EnqueueSpeakerDecision {
        id: "gone-decision".into(),
        recording_id: "gone".into(),
        decision: SpeakerDecisionKind::Individual {
            segment_id: "gone-segment".into(),
            profile_id: Some("person".into()),
        },
        evidence: SpeakerDecisionEvidence::review(&gone_detail, &["gone-segment".to_owned()], None)
            .unwrap(),
        enqueued_at: "2026-01-01T00:00:00Z".into(),
    };
    store.enqueue_speaker_decision(&gone_item).await.unwrap();
    assert_eq!(store.speaker_decision_queue("gone").await.unwrap().len(), 1);
    let gone_operation = prepare_deletion(&pool, "gone", "whole_recording").await;
    sqlx::query("UPDATE transcript_deletions SET completed_at_ms=30 WHERE operation_id=?1")
        .bind(&gone_operation)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        store.speaker_decision_entry("gone-decision").await.unwrap(),
        None
    );
    let recordings: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recordings WHERE id='gone'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(recordings, 0);
}
