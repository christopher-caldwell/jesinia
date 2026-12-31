use super::transcript_candidates::{
    attempt, available_bundle, finish_text, input, owner, start, terminal,
};
use super::*;
use jesinia_application::transcripts::*;

fn services(store: &SqliteStore) -> (TranscriptDecisionService, LibraryService) {
    let store = Arc::new(store.clone());
    (
        TranscriptDecisionService::new(store.clone(), store.clone()),
        LibraryService::new(
            store.clone(),
            store,
            Arc::new(jesinia_infrastructure::artifacts::MacParakeetArtifacts),
        ),
    )
}

fn decision(
    recording_id: &str,
    candidate_id: &str,
    expected_revision: i64,
    decision: CandidateDecision,
) -> DecideCandidateInput {
    DecideCandidateInput {
        recording_id: recording_id.into(),
        candidate_id: candidate_id.into(),
        expected_revision,
        decision,
    }
}

fn restore(recording_id: &str, expected_revision: i64) -> RestoreOriginalInput {
    RestoreOriginalInput {
        recording_id: recording_id.into(),
        expected_revision,
    }
}

async fn correction(
    store: &SqliteStore,
    segment_id: &str,
    revision: usize,
    action: &str,
    text: Option<&str>,
) {
    assert!(
        store
            .correct(
                &Correction {
                    id: format!("{segment_id}-correction-{revision}"),
                    segment_id: segment_id.into(),
                    profile_id: None,
                    replacement_text: text.map(str::to_owned),
                    action: action.into(),
                    created_at: "fixture".into(),
                    batch: None,
                },
                revision,
                None
            )
            .await
            .unwrap()
    );
}

async fn ready(
    store: &SqliteStore,
    recording: &str,
    revision: i64,
    tag: &str,
    workflow: Option<(&str, &str)>,
    sources: &[&str],
) -> TranscriptCandidate {
    let candidate = store
        .create_transcript_candidate(&input(recording, revision, sources))
        .await
        .unwrap();
    for (index, track) in sources.iter().enumerate() {
        let owner = owner(&candidate, track);
        let mut run = attempt(recording, &format!("{tag}-{track}"), track);
        if let Some((key, id)) = workflow {
            run.configuration[key] = json!(id);
        }
        let run = start(store, &owner, run).await;
        assert_eq!(
            finish_text(store, &owner, &run).await,
            CandidateSettlement::Staged(if index + 1 == sources.len() {
                CandidateState::Ready
            } else {
                CandidateState::Staging
            })
        );
    }
    candidate
}

async fn library() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    SqlitePool,
    SqliteStore,
) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("decisions.sqlite");
    create_empty(&path).await.unwrap();
    migrate(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    let store = SqliteStore::new(pool.clone());
    (temp, path, pool, store)
}

#[tokio::test]
async fn populated_0012_upgrade_then_discard_accept_restore_and_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("upgrade.sqlite");
    create_empty(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    apply_through(&pool, 12).await;
    let store = SqliteStore::new(pool.clone());
    store
        .import(&available_bundle("saved", &["mic", "sys"], true))
        .await
        .unwrap();
    for (revision, action, text) in [
        (0, "text", "edited original"),
        (1, "unknown", "edited original"),
        (2, "text", "undo me"),
        (3, "undo", "edited original"),
    ] {
        seed_correction(
            &pool,
            &Correction {
                id: format!("saved-import-correction-{revision}"),
                segment_id: "saved-import".into(),
                profile_id: None,
                replacement_text: Some(text.into()),
                action: action.into(),
                created_at: "fixture".into(),
                batch: None,
            },
        )
        .await;
    }
    let a = ready(
        &store,
        "saved",
        4,
        "rejected-a",
        Some(("meeting_finalization_id", "finalization-a")),
        &["mic", "sys"],
    )
    .await;
    let snapshot = cutover_snapshot(&pool).await;
    let (_, reader) = services(&store);
    let prior_export = reader.export_text("saved").await.unwrap();
    assert!(prior_export.contains("edited original"));
    drop(reader);
    drop(store);
    pool.close().await;

    for _ in 0..2 {
        migrate(&path).await.unwrap();
        let pool = open_existing(&path).await.unwrap();
        assert_eq!(snapshot, cutover_snapshot(&pool).await);
        assert!(matches!(
            library_schema(&path).await.unwrap(),
            LibrarySchema::Ready
        ));
        let (service, _) = services(&SqliteStore::new(pool.clone()));
        let preview = service.inspect("saved").await.unwrap().preview.unwrap();
        assert_eq!(preview.candidate.id, a.id);
        assert_eq!(preview.attempts.len(), 2);
        pool.close().await;
    }
    let pool = open_existing(&path).await.unwrap();
    let store = SqliteStore::new(pool.clone());
    let (service, reader) = services(&store);
    let inspection = service.inspect("saved").await.unwrap();
    assert_eq!(inspection.selection.revision, 4);
    assert_eq!(inspection.selection.correction_sequence, 4);
    assert_eq!(inspection.current.applicable_correction_targets, 1);
    assert_eq!(inspection.restore, RestoreOriginalReadiness::PreviewPending);
    let preview = inspection.preview.unwrap();
    assert!(preview.blockers.is_empty());
    assert_eq!(preview.impact.segment_count, 2);
    assert_eq!(
        preview.impact.unresolved_correction_targets,
        ["saved-import"]
    );
    assert_eq!(preview.attempts[0].segments[0].id, "rejected-a-mic-text");
    assert_eq!(reader.export_text("saved").await.unwrap(), prior_export);
    assert!(
        reader
            .list(Some("rejected-a-mic"))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        service.restore_original(restore("saved", 4)).await,
        Err(RestoreOriginalError::PreviewPending)
    ));

    let reject = decision("saved", &a.id, 4, CandidateDecision::Discard);
    let discarded = service.decide_candidate(reject.clone()).await.unwrap();
    assert_eq!(discarded.resulting_revision, 4);
    assert_eq!(discarded.finalization_id.as_deref(), Some("finalization-a"));
    assert_eq!(discarded.run_ids, ["rejected-a-mic", "rejected-a-sys"]);

    let b = ready(
        &store,
        "saved",
        4,
        "accepted-b",
        Some(("meeting_analysis_id", "analysis-b")),
        &["mic", "sys"],
    )
    .await;
    assert_eq!(
        service.decide_candidate(reject.clone()).await.unwrap(),
        discarded
    );
    let accept = decision("saved", &b.id, 4, CandidateDecision::Accept);
    let accepted = service.decide_candidate(accept.clone()).await.unwrap();
    assert_eq!(accepted.resulting_revision, 5);
    assert_eq!(accepted.analysis_id.as_deref(), Some("analysis-b"));
    assert_eq!(accepted.run_ids, ["accepted-b-mic", "accepted-b-sys"]);
    assert!(
        store
            .current_candidate_publication("saved", &b.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .run("accepted-b-sys")
            .await
            .unwrap()
            .unwrap()
            .configuration["transcript_initialization"]
            .is_null()
    );
    assert_eq!(
        member_ids(&pool, "saved", "current").await,
        ["accepted-b-mic-text", "accepted-b-sys-text"]
    );
    assert_eq!(
        member_ids(&pool, "saved", "original").await,
        ["saved-import"]
    );
    let view = service.inspect("saved").await.unwrap();
    assert_eq!(view.current.unresolved_correction_targets, ["saved-import"]);
    assert_eq!(view.original.applicable_correction_targets, 1);
    assert!(view.preview.is_none());
    assert_eq!(view.restore, RestoreOriginalReadiness::Ready);
    let visible = reader.show("saved").await.unwrap();
    assert_eq!(
        visible.recording.title_override.as_deref(),
        Some("Override saved")
    );
    assert_eq!(visible.unmapped_corrected_segments, ["saved-import"]);
    assert_eq!(visible.corrections.len(), 4);
    assert_eq!(
        resolve("accepted-b-mic-text", &visible.corrections).speaker,
        None
    );
    assert!(
        reader
            .export_text("saved")
            .await
            .unwrap()
            .contains("raw accepted-b-mic-text")
    );
    assert_eq!(
        reader
            .list(Some("raw accepted-b-mic-text"))
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .recording_list_entry("saved", Some("raw accepted-b-mic-text"))
            .await
            .unwrap()
            .unwrap()
            .matches_search
    );
    assert!(
        reader
            .list(Some("edited original"))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        service.original("saved").await.unwrap().segments.unwrap()[0].text,
        "raw saved-import"
    );

    correction(
        &store,
        "accepted-b-mic-text",
        0,
        "text",
        Some("edited replacement"),
    )
    .await;
    assert!(matches!(
        service.restore_original(restore("saved", 5)).await,
        Err(RestoreOriginalError::RevisionConflict { actual: 6 })
    ));
    assert_eq!(
        service.restore_original(restore("saved", 6)).await.unwrap(),
        RestoreOriginalResult {
            revision: 7,
            changed: true
        }
    );
    assert_eq!(
        service.restore_original(restore("saved", 7)).await.unwrap(),
        RestoreOriginalResult {
            revision: 7,
            changed: false
        }
    );
    let restored_snapshot = cutover_snapshot(&pool).await;
    drop((reader, service, store));
    pool.close().await;

    migrate(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    assert_eq!(restored_snapshot, cutover_snapshot(&pool).await);
    let store = SqliteStore::new(pool);
    let (service, reader) = services(&store);
    assert_eq!(service.decide_candidate(accept).await.unwrap(), accepted);
    assert_eq!(service.decide_candidate(reject).await.unwrap(), discarded);
    assert_eq!(
        store.candidate_decision("saved", &a.id).await.unwrap(),
        Some(discarded)
    );
    assert_eq!(
        store.candidate_decision("saved", &b.id).await.unwrap(),
        Some(accepted)
    );
    assert!(
        store
            .candidate_decision("elsewhere", &b.id)
            .await
            .unwrap()
            .is_none()
    );
    let restored = reader.show("saved").await.unwrap();
    let resolved = resolve("saved-import", &restored.corrections);
    assert_eq!(resolved.speaker, Some(SpeakerOverride::Unknown));
    assert_eq!(resolved.text.as_deref(), Some("edited original"));
    assert_eq!(
        restored.unmapped_corrected_segments,
        ["accepted-b-mic-text"]
    );
    assert_eq!(reader.export_text("saved").await.unwrap(), prior_export);
    assert_eq!(reader.list(Some("edited original")).await.unwrap().len(), 1);
    assert!(
        store
            .recording_list_entry("saved", Some("edited original"))
            .await
            .unwrap()
            .unwrap()
            .matches_search
    );
    assert!(
        reader
            .list(Some("edited replacement"))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn competing_clients_exact_retries_and_superseding_preview() {
    let (_temp, path, pool, first) = library().await;
    first
        .import(&available_bundle("race", &["mic"], true))
        .await
        .unwrap();
    let a = ready(&first, "race", 0, "race-a", None, &["mic"]).await;
    let second = SqliteStore::new(open_existing(&path).await.unwrap());
    let (one, _) = services(&first);
    let (two, _) = services(&second);
    let wrong = decision("race", "wrong", 0, CandidateDecision::Discard);
    assert!(matches!(
        two.decide_candidate(wrong).await,
        Err(DecideCandidateError::CandidateChanged)
    ));
    let accept = decision("race", &a.id, 0, CandidateDecision::Accept);
    let discard = decision("race", &a.id, 0, CandidateDecision::Discard);
    let (left, right) = tokio::join!(
        one.decide_candidate(accept.clone()),
        two.decide_candidate(discard.clone())
    );
    let (winner, receipt) = match (left, right) {
        (Ok(receipt), Err(DecideCandidateError::AlreadyDecided)) => (accept, receipt),
        (Err(DecideCandidateError::AlreadyDecided), Ok(receipt)) => (discard, receipt),
        result => panic!("unexpected race result: {result:?}"),
    };
    let next = receipt.resulting_revision;
    let b = ready(&first, "race", next, "race-b", None, &["mic"]).await;
    let repeat = tokio::join!(
        one.decide_candidate(winner.clone()),
        two.decide_candidate(winner.clone())
    );
    assert_eq!(repeat.0.unwrap(), receipt);
    assert_eq!(repeat.1.unwrap(), receipt);
    assert_eq!(
        one.inspect("race")
            .await
            .unwrap()
            .preview
            .unwrap()
            .candidate
            .id,
        b.id
    );
    let mut different_request = winner.clone();
    different_request.expected_revision += 1;
    assert!(matches!(
        two.decide_candidate(different_request).await,
        Err(DecideCandidateError::AlreadyDecided)
    ));
    let b_input = decision("race", &b.id, next, CandidateDecision::Accept);
    let (left, right) = tokio::join!(
        one.decide_candidate(b_input.clone()),
        two.decide_candidate(b_input)
    );
    let accepted = left.unwrap();
    assert_eq!(accepted, right.unwrap());
    assert_eq!(accepted.resulting_revision, next + 1);
    assert_eq!(
        member_ids(&pool, "race", "current").await,
        ["race-b-mic-text"]
    );
    assert_eq!(two.decide_candidate(winner).await.unwrap(), receipt);
    assert_eq!(
        member_ids(&pool, "race", "current").await,
        ["race-b-mic-text"]
    );
}

#[tokio::test]
async fn stale_accept_and_stale_revision_discard_fail_then_late_worker_loses_ownership() {
    let (_temp, path, pool, first) = library().await;
    first
        .import(&available_bundle("stale", &["mic", "sys"], true))
        .await
        .unwrap();
    let pending = first
        .create_transcript_candidate(&input("stale", 0, &["mic", "sys"]))
        .await
        .unwrap();
    let mic = owner(&pending, "mic");
    let mic_run = start(&first, &mic, attempt("stale", "pending-mic", "mic")).await;
    let sys = owner(&pending, "sys");
    let sys_run = start(&first, &sys, attempt("stale", "pending-sys", "sys")).await;
    correction(&first, "stale-import", 0, "unknown", None).await;
    assert_eq!(
        finish_text(&first, &mic, &mic_run).await,
        CandidateSettlement::Staged(CandidateState::Stale)
    );

    let other = SqliteStore::new(open_existing(&path).await.unwrap());
    let (service, _) = services(&other);
    let view = service.inspect("stale").await.unwrap().preview.unwrap();
    assert_eq!(view.candidate.state, CandidateState::Stale);
    assert_eq!(
        view.blockers,
        [
            PreviewBlocker::RevisionChanged,
            PreviewBlocker::SourcePending("stale-sys".into())
        ]
    );
    for kind in [CandidateDecision::Accept, CandidateDecision::Discard] {
        assert!(matches!(
            service
                .decide_candidate(decision("stale", &pending.id, 0, kind))
                .await,
            Err(DecideCandidateError::RevisionConflict { actual: 1 })
        ));
    }
    assert!(matches!(
        service
            .decide_candidate(decision("stale", &pending.id, 1, CandidateDecision::Accept))
            .await,
        Err(DecideCandidateError::Ineligible(CandidateState::Stale))
    ));
    let discarded = service
        .decide_candidate(decision(
            "stale",
            &pending.id,
            1,
            CandidateDecision::Discard,
        ))
        .await
        .unwrap();
    assert_eq!(discarded.resulting_revision, 1);
    let interrupted = other.run("pending-sys").await.unwrap().unwrap();
    assert_eq!(interrupted.status, "interrupted");
    assert!(interrupted.configuration["cancellation_requested_at"].is_string());
    let new_candidate = ready(&other, "stale", 1, "replacement", None, &["mic", "sys"]).await;
    assert!(matches!(
        first
            .finish_candidate_run(
                &sys,
                &terminal(&sys_run, "completed"),
                &[run_segment(&sys_run)]
            )
            .await,
        Err(jesinia_application::transcripts::TranscriptCandidateError::NotFound)
    ));
    assert_eq!(
        service
            .inspect("stale")
            .await
            .unwrap()
            .preview
            .unwrap()
            .candidate
            .id,
        new_candidate.id
    );
    assert_eq!(
        member_ids(&pool, "stale", "current").await,
        ["stale-import"]
    );
    assert!(other.run("pending-mic").await.unwrap().is_some());
    assert!(
        other
            .candidate_run_segments(&sys, &sys_run.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn rollback_after_receipt_insert_preserves_selection_preview_and_running_work() {
    let (_temp, _path, pool, store) = library().await;
    store
        .import(&available_bundle("rollback", &["mic"], true))
        .await
        .unwrap();
    let (service, _) = services(&store);
    let a = ready(&store, "rollback", 0, "rollback-a", None, &["mic"]).await;
    let accept = decision("rollback", &a.id, 0, CandidateDecision::Accept);
    let trigger = "CREATE TRIGGER block_release BEFORE DELETE ON transcript_candidates
                   BEGIN SELECT RAISE(ABORT, 'injected release failure'); END";
    sqlx::query(trigger).execute(&pool).await.unwrap();
    let before = cutover_snapshot(&pool).await;
    assert!(matches!(
        service.decide_candidate(accept.clone()).await,
        Err(DecideCandidateError::Persistence(_))
    ));
    assert_eq!(cutover_snapshot(&pool).await, before);
    assert!(
        store
            .candidate_decision("rollback", &a.id)
            .await
            .unwrap()
            .is_none()
    );
    sqlx::query("DROP TRIGGER block_release")
        .execute(&pool)
        .await
        .unwrap();
    service.decide_candidate(accept).await.unwrap();

    let b = store
        .create_transcript_candidate(&input("rollback", 1, &["mic"]))
        .await
        .unwrap();
    let b_owner = owner(&b, "mic");
    let running = start(&store, &b_owner, attempt("rollback", "running-b", "mic")).await;
    let discard = decision("rollback", &b.id, 1, CandidateDecision::Discard);
    sqlx::query(trigger).execute(&pool).await.unwrap();
    let before = cutover_snapshot(&pool).await;
    assert!(matches!(
        service.decide_candidate(discard.clone()).await,
        Err(DecideCandidateError::Persistence(_))
    ));
    assert_eq!(cutover_snapshot(&pool).await, before);
    assert!(
        store
            .candidate_decision("rollback", &b.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store.run(&running.id).await.unwrap().unwrap().status,
        "running"
    );
    sqlx::query("DROP TRIGGER block_release")
        .execute(&pool)
        .await
        .unwrap();
    service.decide_candidate(discard).await.unwrap();

    sqlx::query(
        "CREATE TRIGGER block_restore BEFORE INSERT ON transcript_members
                 WHEN NEW.slot = 'current' AND NEW.kind = 'import'
                 BEGIN SELECT RAISE(ABORT, 'injected restore failure'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let before = cutover_snapshot(&pool).await;
    assert!(matches!(
        service.restore_original(restore("rollback", 1)).await,
        Err(RestoreOriginalError::Persistence(_))
    ));
    assert_eq!(cutover_snapshot(&pool).await, before);
    sqlx::query("DROP TRIGGER block_restore")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        service
            .restore_original(restore("rollback", 1))
            .await
            .unwrap()
            .changed
    );
}

#[tokio::test]
async fn partial_empty_and_ambiguous_evidence_stay_explicit() {
    let (_temp, _path, pool, store) = library().await;
    store
        .import(&available_bundle("partial", &["mic", "sys"], true))
        .await
        .unwrap();
    let (service, reader) = services(&store);
    let partial = store
        .create_transcript_candidate(&input("partial", 0, &["mic"]))
        .await
        .unwrap();
    let mic = owner(&partial, "mic");
    let run = start(&store, &mic, attempt("partial", "partial-mic", "mic")).await;
    assert_eq!(
        finish_text(&store, &mic, &run).await,
        CandidateSettlement::Staged(CandidateState::Ineligible)
    );
    let preview = service.inspect("partial").await.unwrap().preview.unwrap();
    assert_eq!(preview.blockers, [PreviewBlocker::PartialRecording]);
    assert_eq!(preview.attempts[0].segments.len(), 1);
    assert!(matches!(
        service
            .decide_candidate(decision(
                "partial",
                &partial.id,
                0,
                CandidateDecision::Accept
            ))
            .await,
        Err(DecideCandidateError::Ineligible(CandidateState::Ineligible))
    ));
    service
        .decide_candidate(decision(
            "partial",
            &partial.id,
            0,
            CandidateDecision::Discard,
        ))
        .await
        .unwrap();
    let empty = store
        .create_transcript_candidate(&input("partial", 0, &["mic", "sys"]))
        .await
        .unwrap();
    let mic = owner(&empty, "mic");
    let run = start(&store, &mic, attempt("partial", "empty-mic", "mic")).await;
    let sys = owner(&empty, "sys");
    let sys_run = start(&store, &sys, attempt("partial", "text-sys", "sys")).await;
    assert_eq!(
        finish_text(&store, &sys, &sys_run).await,
        CandidateSettlement::Staged(CandidateState::Staging)
    );
    assert_eq!(
        store
            .finish_candidate_run(&mic, &terminal(&run, "completed"), &[])
            .await
            .unwrap(),
        CandidateSettlement::Staged(CandidateState::Ineligible)
    );
    let preview = service.inspect("partial").await.unwrap().preview.unwrap();
    assert_eq!(
        preview.blockers,
        [PreviewBlocker::SourceIneligible("partial-mic".into())]
    );
    assert!(preview.attempts[0].segments.is_empty());
    assert!(matches!(
        service
            .decide_candidate(decision("partial", &empty.id, 0, CandidateDecision::Accept))
            .await,
        Err(DecideCandidateError::Ineligible(CandidateState::Ineligible))
    ));
    assert!(
        reader
            .export_text("partial")
            .await
            .unwrap()
            .contains("raw partial-import")
    );

    // Model the saved state of an older library with an ambiguous selected
    // zero-text run and no provable Original cohort.
    store
        .import(&available_bundle("ambiguous", &["mic"], false))
        .await
        .unwrap();
    let legacy = completed("ambiguous", "legacy-empty", Some("ambiguous-mic"), None, 1);
    seed_run(&pool, &legacy, false).await;
    sqlx::query(
        "INSERT INTO transcript_members(recording_id, slot, kind, source_id)
                 VALUES ('ambiguous', 'current', 'run', 'legacy-empty')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE transcript_state SET current_ambiguous = 1, history_ambiguous = 1
                 WHERE recording_id = 'ambiguous'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let view = service.inspect("ambiguous").await.unwrap();
    assert_eq!(view.selection.current, TranscriptAvailability::Empty);
    assert_eq!(view.selection.original, TranscriptAvailability::Absent);
    assert!(view.selection.current_ambiguous && view.selection.history_ambiguous);
    assert!(matches!(
        service.restore_original(restore("ambiguous", 0)).await,
        Err(RestoreOriginalError::OriginalAbsent)
    ));
    let ready = ready(&store, "ambiguous", 0, "proved", None, &["mic"]).await;
    service
        .decide_candidate(decision(
            "ambiguous",
            &ready.id,
            0,
            CandidateDecision::Accept,
        ))
        .await
        .unwrap();
    let view = service.inspect("ambiguous").await.unwrap();
    assert_eq!(view.selection.current, TranscriptAvailability::HasSegments);
    assert!(!view.selection.current_ambiguous && view.selection.history_ambiguous);
    assert!(
        service
            .original("ambiguous")
            .await
            .unwrap()
            .segments
            .is_none()
    );
    assert!(store.run("legacy-empty").await.unwrap().is_some());
}

#[tokio::test]
async fn impact_warns_only_for_active_exact_targets_newly_displaced_from_current() {
    let (_temp, _path, pool, store) = library().await;
    let mut bundle = available_bundle("impact", &["mic"], true);
    let undone = "impact-fully-undone";
    let kept = "impact-import";
    bundle
        .segments
        .push(segment("impact", "import:impact", None, undone));
    store.import(&bundle).await.unwrap();

    correction(&store, undone, 0, "unknown", None).await;
    correction(&store, undone, 1, "undo", None).await;
    correction(&store, kept, 0, "text", Some("kept original wording")).await;
    correction(&store, kept, 1, "unknown", Some("kept original wording")).await;
    correction(&store, kept, 2, "text", Some("undone wording")).await;
    correction(&store, kept, 3, "undo", Some("kept original wording")).await;
    let (service, reader) = services(&store);

    let a = ready(&store, "impact", 6, "impact-a", None, &["mic"]).await;
    let inspected = service.inspect("impact").await.unwrap();
    assert_eq!(inspected.selection.correction_sequence, 6);
    assert_eq!(inspected.current.applicable_correction_targets, 1);
    assert_eq!(inspected.current.unresolved_correction_count(), 0);
    let preview = inspected.preview.unwrap();
    assert_eq!(preview.impact.unresolved_correction_targets, [kept]);
    assert_eq!(preview.impact.newly_unresolved_correction_targets, [kept]);

    service
        .decide_candidate(decision("impact", &a.id, 6, CandidateDecision::Accept))
        .await
        .unwrap();
    let first_replacement = "impact-a-mic-text";
    correction(&store, first_replacement, 0, "unknown", None).await;
    let b = ready(&store, "impact", 8, "impact-b", None, &["mic"]).await;
    let inspected = service.inspect("impact").await.unwrap();
    assert_eq!(inspected.current.unresolved_correction_targets, [kept]);
    assert!(
        inspected
            .current
            .newly_unresolved_correction_targets
            .is_empty()
    );
    let preview = inspected.preview.unwrap();
    assert_eq!(
        preview.impact.unresolved_correction_targets,
        [first_replacement, kept]
    );
    assert_eq!(
        preview.impact.newly_unresolved_correction_targets,
        [first_replacement]
    );

    service
        .decide_candidate(decision("impact", &b.id, 8, CandidateDecision::Accept))
        .await
        .unwrap();
    let second_replacement = "impact-b-mic-text";
    correction(
        &store,
        second_replacement,
        0,
        "text",
        Some("edited replacement"),
    )
    .await;
    let inspected = service.inspect("impact").await.unwrap();
    assert_eq!(inspected.selection.revision, 10);
    assert_eq!(inspected.selection.correction_sequence, 8);
    assert_eq!(
        inspected.current.unresolved_correction_targets,
        [first_replacement, kept]
    );
    assert_eq!(inspected.original.applicable_correction_targets, 1);
    assert_eq!(
        inspected.original.unresolved_correction_targets,
        [first_replacement, second_replacement]
    );
    assert_eq!(
        inspected.original.newly_unresolved_correction_targets,
        [second_replacement]
    );

    let raw = evidence(&pool).await;
    service
        .restore_original(restore("impact", 10))
        .await
        .unwrap();
    let inspected = service.inspect("impact").await.unwrap();
    assert_eq!(inspected.selection.revision, 11);
    assert_eq!(inspected.selection.correction_sequence, 8);
    assert_eq!(
        inspected.current.unresolved_correction_targets,
        [first_replacement, second_replacement]
    );
    assert_eq!(inspected.current.applicable_correction_targets, 1);
    assert!(
        inspected
            .original
            .newly_unresolved_correction_targets
            .is_empty()
    );
    assert_eq!(evidence(&pool).await, raw);
    let restored = reader.show("impact").await.unwrap();
    assert_eq!(
        restored
            .corrections
            .iter()
            .filter(|row| row.segment_id == undone)
            .count(),
        2
    );
    assert!(!resolve(undone, &restored.corrections).can_undo);
    let resolved = resolve(kept, &restored.corrections);
    assert_eq!(resolved.text.as_deref(), Some("kept original wording"));
    assert_eq!(resolved.speaker, Some(SpeakerOverride::Unknown));
    assert!(
        reader
            .export_text("impact")
            .await
            .unwrap()
            .contains("kept original wording")
    );
}
