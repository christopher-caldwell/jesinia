//! Durable reviewed speaker decision queue over synthetic transcript rows.
use super::*;
use jesinia_application::speakers::{
    CancelSpeakerDecisionOutcome, CompleteSpeakerDecisionInput, CompleteSpeakerDecisionOutcome,
    EnqueueSpeakerDecision, EnqueueSpeakerDecisionOutcome, EnrollmentTransactions, EnrollmentUnit,
    QueuedRematchCandidate, RematchEvidence, ReviewedCorrectionStore, SavedRematchPass,
    SavedRematchResult, SettleSpeakerDecisionInput, SettleSpeakerDecisionOutcome,
    SpeakerDecisionEvidence, SpeakerDecisionKind, SpeakerDecisionOutcome, SpeakerDecisionPreflight,
    SpeakerDecisionQueueQueries, SpeakerDecisionQueueStatus, SpeakerDecisionQueueStore,
    SpeakerDecisionQueueWrites, SpeakerDecisionSettlement, SuggestionQueueAction,
};
use jesinia_application::{PlayAudioInput, RecordingDetail};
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

fn suggestion_candidate(i: usize) -> QueuedRematchCandidate {
    let segment_id = format!("row-{i:02}-a");
    let start_ms = 4_000 + (i as i64) * 2_000;
    let end_ms = start_ms + 400;
    QueuedRematchCandidate {
        pass_id: "pass-01".into(),
        segment_id,
        proposed_profile_id: "person".into(),
        evidence: RematchEvidence {
            id: format!("evidence-{i:02}"),
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms,
            end_ms,
            source_sha256: format!("synthetic-sha-{i:02}"),
            transcription_run_id: "import:r".into(),
            speaker_run_id: "speakers-track".into(),
            model: "wespeaker-voxceleb-resnet34".into(),
            revision: "1".into(),
            reference_fingerprint: "synthetic-references".into(),
        },
        interval: PlayAudioInput {
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms,
            duration_ms: end_ms - start_ms,
        },
        decisions: 0,
    }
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
    let pass = SavedRematchPass {
        pass_id: "pass-01".into(),
        recording_id: "r".into(),
        completed_at: "2026-01-01T00:00:00Z".into(),
        transcript_revision: 0,
        voice: None,
        unplaced_human_decisions: vec![],
        outcomes: vec![],
    };
    sqlx::query("INSERT INTO rematch_passes(id, recording_id, data) VALUES ('pass-01', 'r', ?1)")
        .bind(serde_json::to_string(&pass).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    for i in (0..50).filter(|i| i % 3 == 2) {
        let candidate = suggestion_candidate(i);
        let result = SavedRematchResult::Suggested {
            newly: false,
            evidence: candidate.evidence,
            score: Some(0.9),
            margin: Some(0.1),
        };
        sqlx::query(
            "INSERT INTO rematch_outcomes(pass_id, ordinal, segment_id, profile_id, data)
             VALUES ('pass-01', ?1, ?2, 'person', ?3)",
        )
        .bind(i as i64)
        .bind(&candidate.segment_id)
        .bind(serde_json::to_string(&result).unwrap())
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
    let (decision, targets) = match i % 3 {
        0 => (
            SpeakerDecisionKind::Individual {
                segment_id: a.clone(),
                profile_id: Some("person".into()),
            },
            vec![a],
        ),
        1 => (
            SpeakerDecisionKind::SelectedGroup {
                profile_id: "person".into(),
                segment_ids: vec![a.clone(), b.clone()],
            },
            vec![a, b],
        ),
        _ => {
            let candidate = suggestion_candidate(i);
            let target = candidate.segment_id.clone();
            (
                SpeakerDecisionKind::Suggestion {
                    candidate: Box::new(candidate),
                    action: SuggestionQueueAction::Accept,
                    replacement_profile_id: None,
                },
                vec![target],
            )
        }
    };
    let evidence = SpeakerDecisionEvidence::review(detail, &targets).unwrap();
    EnqueueSpeakerDecision {
        id: id.into(),
        recording_id: "r".into(),
        decision,
        evidence,
        enqueued_at: enqueued_at.into(),
    }
}

async fn write_correction<U>(
    store: &SqliteStore,
    unit: &mut U,
    id: &str,
    segment_id: &str,
    profile_id: Option<&str>,
    action: &str,
    expected: usize,
) where
    U: EnrollmentUnit,
    SqliteStore: ReviewedCorrectionStore<U>,
{
    let correction = Correction {
        id: id.into(),
        segment_id: segment_id.into(),
        profile_id: profile_id.map(str::to_owned),
        replacement_text: None,
        action: action.into(),
        created_at: "2026-01-01T00:00:00Z".into(),
        batch: None,
    };
    assert!(
        store
            .insert_held_correction(unit, &correction, expected, profile_id)
            .await
            .unwrap()
    );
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
        .claim_next_speaker_decision("worker-a", "2026-01-01T00:01:00Z", "2026-01-01T01:00:00Z")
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
    // The stored suggestion keeps the proposed person and exact candidate.
    let stored_suggestion = queue
        .iter()
        .find(|entry| entry.id == "decision-02")
        .unwrap();
    let SpeakerDecisionKind::Suggestion {
        candidate,
        action,
        replacement_profile_id,
    } = &stored_suggestion.decision
    else {
        panic!("suggestion kind did not persist");
    };
    assert_eq!(candidate.pass_id, "pass-01");
    assert_eq!(candidate.proposed_profile_id, "person");
    assert_eq!(candidate.decisions, 0);
    assert_eq!(
        (candidate.interval.start_ms, candidate.interval.duration_ms),
        (candidate.evidence.start_ms, 400)
    );
    assert_eq!(*action, SuggestionQueueAction::Accept);
    assert!(replacement_profile_id.is_none());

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

    // Invalid target/evidence shapes and duplicate targets are refused before insert.
    let mut bad = items[1].clone();
    bad.id = "bad-shape".into();
    bad.decision = SpeakerDecisionKind::SelectedGroup {
        profile_id: "person".into(),
        segment_ids: vec!["row-01-a".into(), "row-01-a".into()],
    };
    assert!(reopened.enqueue_speaker_decision(&bad).await.is_err());
    let mut mismatched = items[0].clone();
    mismatched.id = "mismatched-evidence".into();
    mismatched.evidence = items[1].evidence.clone();
    assert!(
        reopened
            .enqueue_speaker_decision(&mismatched)
            .await
            .is_err()
    );
    assert_eq!(
        reopened.speaker_decision_queue("r").await.unwrap().len(),
        50
    );

    // Ordered claim resumes after the already claimed first row.
    let second = reopened
        .claim_next_speaker_decision("worker-b", "2026-01-01T00:02:00Z", "2026-01-01T01:00:00Z")
        .await
        .unwrap()
        .expect("second decision claims");
    assert_eq!(second.id, "decision-01");
    assert_eq!(second.status, SpeakerDecisionQueueStatus::Claimed);
    assert_eq!(second.attempts, 1);

    // A live concurrent owner cannot recover the first owner's unexpired claim
    // or settle it with the other claim token.
    assert_eq!(
        reopened
            .recover_claimed_speaker_decisions("2026-01-01T00:30:00Z")
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        reopened
            .settle_speaker_decision(&SettleSpeakerDecisionInput {
                id: "decision-00".into(),
                claim_token: second.claim.as_ref().unwrap().token.clone(),
                settled_at: "2026-01-01T00:02:10Z".into(),
                outcome: SpeakerDecisionSettlement::Conflict {
                    reason: "wrong owner".into(),
                },
            })
            .await
            .unwrap(),
        SettleSpeakerDecisionOutcome::ClaimLost
    );
    assert_eq!(
        reopened
            .speaker_decision_entry("decision-00")
            .await
            .unwrap()
            .unwrap()
            .status,
        SpeakerDecisionQueueStatus::Claimed
    );

    // After the lease expires, restart recovery requeues both claims and
    // invalidates their old tokens.
    assert_eq!(
        reopened
            .recover_claimed_speaker_decisions("2026-01-01T01:00:00Z")
            .await
            .unwrap(),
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
        outcome: SpeakerDecisionSettlement::Conflict {
            reason: "late completion".into(),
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
        .claim_next_speaker_decision("worker-c", "2026-01-01T00:03:00Z", "2026-01-01T02:00:00Z")
        .await
        .unwrap()
        .expect("recovered row reclaims first");
    assert_eq!(reclaimed.id, "decision-00");
    assert_eq!(reclaimed.attempts, 2);
    let reclaimed_token = reclaimed.claim.as_ref().unwrap().token.clone();
    assert_ne!(reclaimed_token, first_token);

    // A correction after claim makes the reviewed target stale. Preflight and
    // completion refuse it, and standalone settlement can only record conflict.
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
    let mut stale_unit = reopened.begin_enrollment().await.unwrap();
    assert_eq!(
        reopened
            .preflight_speaker_decision(&mut stale_unit, "decision-00", &reclaimed_token)
            .await
            .unwrap(),
        SpeakerDecisionPreflight::StaleTarget
    );
    assert_eq!(
        reopened
            .complete_speaker_decision(
                &mut stale_unit,
                &CompleteSpeakerDecisionInput {
                    id: "decision-00".into(),
                    claim_token: reclaimed_token.clone(),
                    settled_at: "2026-01-01T00:04:10Z".into(),
                    correction_ids: vec!["correction-00".into()],
                }
            )
            .await
            .unwrap(),
        CompleteSpeakerDecisionOutcome::UnlinkedResult
    );
    drop(stale_unit);
    let stale = reopened
        .settle_speaker_decision(&SettleSpeakerDecisionInput {
            id: "decision-00".into(),
            claim_token: reclaimed_token,
            settled_at: "2026-01-01T00:04:30Z".into(),
            outcome: SpeakerDecisionSettlement::Conflict {
                reason: "target changed".into(),
            },
        })
        .await
        .unwrap();
    let SettleSpeakerDecisionOutcome::Settled(stale) = stale else {
        panic!("stale decision did not settle as conflict");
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
        Some("2026-01-01T00:05:00.000000000Z")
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
        .claim_next_speaker_decision("worker-d", "2026-01-01T00:06:00Z", "2026-01-01T02:00:00Z")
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
                outcome: SpeakerDecisionSettlement::Conflict {
                    reason: "cancelled".into(),
                },
            })
            .await
            .unwrap(),
        SettleSpeakerDecisionOutcome::Cancelled
    );

    // Unrelated edit elsewhere does not stale the job's exact target.
    store
        .correct(
            &Correction {
                id: "unrelated-40".into(),
                segment_id: "row-40-a".into(),
                profile_id: Some("person".into()),
                replacement_text: None,
                action: "assign".into(),
                created_at: "2026-01-01T00:06:50Z".into(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    let third = reopened
        .claim_next_speaker_decision("worker-e", "2026-01-01T00:07:00Z", "2026-01-01T02:00:00Z")
        .await
        .unwrap()
        .expect("decision-03 claims next");
    assert_eq!(third.id, "decision-03");
    let third_token = third.claim.as_ref().unwrap().token.clone();
    let mut third_unit = reopened.begin_enrollment().await.unwrap();
    assert!(matches!(
        reopened
            .preflight_speaker_decision(&mut third_unit, "decision-03", &third_token)
            .await
            .unwrap(),
        SpeakerDecisionPreflight::Ready(_)
    ));
    // Fabricated Applied completion is refused without an actual correction.
    assert_eq!(
        reopened
            .complete_speaker_decision(
                &mut third_unit,
                &CompleteSpeakerDecisionInput {
                    id: "decision-03".into(),
                    claim_token: third_token.clone(),
                    settled_at: "2026-01-01T00:07:10Z".into(),
                    correction_ids: vec!["fabricated-03".into()],
                }
            )
            .await
            .unwrap(),
        CompleteSpeakerDecisionOutcome::UnlinkedResult
    );
    write_correction(
        &reopened,
        &mut third_unit,
        "correction-03",
        "row-03-a",
        Some("person"),
        "assign",
        0,
    )
    .await;
    assert_eq!(
        reopened
            .complete_speaker_decision(
                &mut third_unit,
                &CompleteSpeakerDecisionInput {
                    id: "decision-03".into(),
                    claim_token: third_token.clone(),
                    settled_at: "2026-01-01T00:07:15Z".into(),
                    correction_ids: vec!["fabricated-03".into()],
                }
            )
            .await
            .unwrap(),
        CompleteSpeakerDecisionOutcome::UnlinkedResult
    );
    let settled = reopened
        .complete_speaker_decision(
            &mut third_unit,
            &CompleteSpeakerDecisionInput {
                id: "decision-03".into(),
                claim_token: third_token,
                settled_at: "2026-01-01T00:07:30Z".into(),
                correction_ids: vec!["correction-03".into()],
            },
        )
        .await
        .unwrap();
    let CompleteSpeakerDecisionOutcome::Settled(settled) = settled else {
        panic!("own write did not complete");
    };
    assert_eq!(settled.status, SpeakerDecisionQueueStatus::Settled);
    assert_eq!(
        settled.outcome,
        Some(SpeakerDecisionOutcome::Applied {
            correction_ids: vec!["correction-03".into()]
        })
    );
    third_unit.commit().await.unwrap();
    assert_eq!(
        reopened
            .speaker_decision_entry("decision-03")
            .await
            .unwrap()
            .unwrap()
            .outcome,
        Some(SpeakerDecisionOutcome::Applied {
            correction_ids: vec!["correction-03".into()]
        })
    );

    // A selected group needs each target's actual linked correction.
    let group = reopened
        .claim_next_speaker_decision("worker-e", "2026-01-01T00:08:00Z", "2026-01-01T02:00:00Z")
        .await
        .unwrap()
        .expect("decision-04 claims next");
    assert_eq!(group.id, "decision-04");
    let group_token = group.claim.as_ref().unwrap().token.clone();
    // A correction for the wrong person is not a linked completion and the
    // caller's transaction can roll it back without touching the claim.
    let mut wrong_unit = reopened.begin_enrollment().await.unwrap();
    assert!(matches!(
        reopened
            .preflight_speaker_decision(&mut wrong_unit, "decision-04", &group_token)
            .await
            .unwrap(),
        SpeakerDecisionPreflight::Ready(_)
    ));
    write_correction(
        &reopened,
        &mut wrong_unit,
        "wrong-04-a",
        "row-04-a",
        Some("other"),
        "assign",
        0,
    )
    .await;
    write_correction(
        &reopened,
        &mut wrong_unit,
        "wrong-04-b",
        "row-04-b",
        Some("other"),
        "assign",
        0,
    )
    .await;
    assert_eq!(
        reopened
            .complete_speaker_decision(
                &mut wrong_unit,
                &CompleteSpeakerDecisionInput {
                    id: "decision-04".into(),
                    claim_token: group_token.clone(),
                    settled_at: "2026-01-01T00:08:10Z".into(),
                    correction_ids: vec!["wrong-04-a".into(), "wrong-04-b".into()],
                },
            )
            .await
            .unwrap(),
        CompleteSpeakerDecisionOutcome::UnlinkedResult
    );
    drop(wrong_unit);
    assert_eq!(
        reopened
            .speaker_decision_entry("decision-04")
            .await
            .unwrap()
            .unwrap()
            .status,
        SpeakerDecisionQueueStatus::Claimed
    );
    let mut group_unit = reopened.begin_enrollment().await.unwrap();
    assert!(matches!(
        reopened
            .preflight_speaker_decision(&mut group_unit, "decision-04", &group_token)
            .await
            .unwrap(),
        SpeakerDecisionPreflight::Ready(_)
    ));
    write_correction(
        &reopened,
        &mut group_unit,
        "correction-04-a",
        "row-04-a",
        Some("person"),
        "assign",
        0,
    )
    .await;
    write_correction(
        &reopened,
        &mut group_unit,
        "correction-04-b",
        "row-04-b",
        Some("person"),
        "assign",
        0,
    )
    .await;
    let group_settled = reopened
        .complete_speaker_decision(
            &mut group_unit,
            &CompleteSpeakerDecisionInput {
                id: "decision-04".into(),
                claim_token: group_token,
                settled_at: "2026-01-01T00:08:30Z".into(),
                correction_ids: vec!["correction-04-b".into(), "correction-04-a".into()],
            },
        )
        .await
        .unwrap();
    let CompleteSpeakerDecisionOutcome::Settled(group_settled) = group_settled else {
        panic!("group own write did not complete");
    };
    assert_eq!(
        group_settled.outcome,
        Some(SpeakerDecisionOutcome::Applied {
            correction_ids: vec!["correction-04-a".into(), "correction-04-b".into()]
        })
    );
    group_unit.commit().await.unwrap();

    // A suggestion completes only with the actual correction for the reviewed
    // pass outcome and chosen person.
    let suggestion = reopened
        .claim_next_speaker_decision("worker-e", "2026-01-01T00:09:00Z", "2026-01-01T02:00:00Z")
        .await
        .unwrap()
        .expect("decision-05 claims next");
    assert_eq!(suggestion.id, "decision-05");
    let suggestion_token = suggestion.claim.as_ref().unwrap().token.clone();
    let mut suggestion_unit = reopened.begin_enrollment().await.unwrap();
    assert!(matches!(
        reopened
            .preflight_speaker_decision(&mut suggestion_unit, "decision-05", &suggestion_token)
            .await
            .unwrap(),
        SpeakerDecisionPreflight::Ready(_)
    ));
    write_correction(
        &reopened,
        &mut suggestion_unit,
        "correction-05",
        "row-05-a",
        Some("person"),
        "assign",
        0,
    )
    .await;
    let suggestion_settled = reopened
        .complete_speaker_decision(
            &mut suggestion_unit,
            &CompleteSpeakerDecisionInput {
                id: "decision-05".into(),
                claim_token: suggestion_token,
                settled_at: "2026-01-01T00:09:30Z".into(),
                correction_ids: vec!["correction-05".into()],
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        suggestion_settled,
        CompleteSpeakerDecisionOutcome::Settled(entry)
            if entry.outcome
                == Some(SpeakerDecisionOutcome::Applied {
                    correction_ids: vec!["correction-05".into()]
                })
    ));
    suggestion_unit.commit().await.unwrap();

    // Expiry checks compare canonical UTC instants, not raw offset or
    // fractional-second strings.
    let offset_claim = reopened
        .claim_next_speaker_decision(
            "worker-f",
            "2026-01-01T02:00:00.500+01:00",
            "2026-01-01T01:02:00.123456789Z",
        )
        .await
        .unwrap()
        .expect("decision-06 claims next");
    assert_eq!(offset_claim.id, "decision-06");
    let offset_claim = offset_claim.claim.as_ref().unwrap();
    assert_eq!(offset_claim.claimed_at, "2026-01-01T01:00:00.500000000Z");
    assert_eq!(offset_claim.expires_at, "2026-01-01T01:02:00.123456789Z");
    assert_eq!(
        reopened
            .recover_claimed_speaker_decisions("2026-01-01T01:02:00.123456788Z")
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        reopened
            .recover_claimed_speaker_decisions("2026-01-01T02:02:00.123456789+01:00")
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        reopened
            .speaker_decision_entry("decision-06")
            .await
            .unwrap()
            .unwrap()
            .status,
        SpeakerDecisionQueueStatus::Queued
    );
}

#[tokio::test]
async fn suggestion_rejection_queue_completion_requires_actual_reject_correction() {
    let (_tmp, _path, store) = queue_scene().await;
    let detail = store.detail("r").await.unwrap().unwrap();
    let mut item = decision_item(&detail, 2, "reject-suggestion", "2026-01-01T00:00:00Z");
    item.decision = SpeakerDecisionKind::Suggestion {
        candidate: Box::new(suggestion_candidate(2)),
        action: SuggestionQueueAction::Reject,
        replacement_profile_id: None,
    };
    store.enqueue_speaker_decision(&item).await.unwrap();
    let claimed = store
        .claim_next_speaker_decision("worker-r", "2026-01-01T00:01:00Z", "2026-01-01T01:00:00Z")
        .await
        .unwrap()
        .expect("reject decision claimed");
    let token = claimed.claim.as_ref().unwrap().token.clone();

    // An assignment correction is not a linked rejection.
    let mut wrong_unit = store.begin_enrollment().await.unwrap();
    assert!(matches!(
        store
            .preflight_speaker_decision(&mut wrong_unit, "reject-suggestion", &token)
            .await
            .unwrap(),
        SpeakerDecisionPreflight::Ready(_)
    ));
    write_correction(
        &store,
        &mut wrong_unit,
        "wrong-reject",
        "row-02-a",
        Some("person"),
        "assign",
        0,
    )
    .await;
    assert_eq!(
        store
            .complete_speaker_decision(
                &mut wrong_unit,
                &CompleteSpeakerDecisionInput {
                    id: "reject-suggestion".into(),
                    claim_token: token.clone(),
                    settled_at: "2026-01-01T00:02:00Z".into(),
                    correction_ids: vec!["wrong-reject".into()],
                }
            )
            .await
            .unwrap(),
        CompleteSpeakerDecisionOutcome::UnlinkedResult
    );
    drop(wrong_unit);

    let mut unit = store.begin_enrollment().await.unwrap();
    assert!(matches!(
        store
            .preflight_speaker_decision(&mut unit, "reject-suggestion", &token)
            .await
            .unwrap(),
        SpeakerDecisionPreflight::Ready(_)
    ));
    write_correction(
        &store,
        &mut unit,
        "actual-reject",
        "row-02-a",
        None,
        "reject",
        0,
    )
    .await;
    let settled = store
        .complete_speaker_decision(
            &mut unit,
            &CompleteSpeakerDecisionInput {
                id: "reject-suggestion".into(),
                claim_token: token,
                settled_at: "2026-01-01T00:02:30Z".into(),
                correction_ids: vec!["actual-reject".into()],
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        settled,
        CompleteSpeakerDecisionOutcome::Settled(entry)
            if entry.outcome
                == Some(SpeakerDecisionOutcome::Applied {
                    correction_ids: vec!["actual-reject".into()]
                })
    ));
    unit.commit().await.unwrap();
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
        evidence: SpeakerDecisionEvidence::review(&gone_detail, &["gone-segment".to_owned()])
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
