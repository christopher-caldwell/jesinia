use super::*;
use jesinia_application::{
    jobs::{OWNERSHIP_PROTOCOL, ProcessingQueries, RecoveryWrites},
    processing_control::{CONTROL_PROTOCOL, RunControlWrites},
    transcripts::*,
};

async fn library() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    SqlitePool,
    SqliteStore,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("candidates.sqlite");
    create_empty(&path).await.unwrap();
    migrate(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    let store = SqliteStore::new(pool.clone());
    (dir, path, pool, store)
}

pub(super) fn available_bundle(id: &str, sources: &[&str], imported: bool) -> ImportBundle {
    let mut bundle = bundle(id, sources, imported);
    for track in &mut bundle.tracks {
        track.available = true;
    }
    bundle
}

pub(super) fn input(recording: &str, revision: i64, tracks: &[&str]) -> CreateTranscriptCandidate {
    CreateTranscriptCandidate {
        recording_id: recording.into(),
        expected_revision: revision,
        track_ids: tracks
            .iter()
            .map(|track| format!("{recording}-{track}"))
            .collect(),
        model: "fixture".into(),
        model_revision: "v1".into(),
    }
}

pub(super) fn owner(candidate: &TranscriptCandidate, track: &str) -> CandidateRunOwner {
    CandidateRunOwner {
        candidate_id: candidate.id.clone(),
        track_id: format!("{}-{track}", candidate.recording_id),
    }
}

pub(super) fn attempt(recording: &str, id: &str, track: &str) -> ProcessingRun {
    let track_id = format!("{recording}-{track}");
    let mut run = completed(recording, id, Some(&track_id), None, 2);
    run.status = "running".into();
    run.completed_at = None;
    run.configuration["request"]["recording_id"] = json!(recording);
    run.configuration["request"]["track_id"] = json!(track_id);
    run.configuration["request"]["model"] = json!(run.model);
    run.configuration["ownership_protocol"] = json!(OWNERSHIP_PROTOCOL);
    run.configuration["control_protocol"] = json!(CONTROL_PROTOCOL);
    run
}

pub(super) fn terminal(run: &ProcessingRun, status: &str) -> ProcessingRun {
    let mut done = run.clone();
    done.status = status.into();
    done.completed_at = Some("2026-12-28T12:01:00Z".into());
    done
}

pub(super) async fn start(
    writes: &dyn TranscriptCandidateWrites,
    owner: &CandidateRunOwner,
    run: ProcessingRun,
) -> ProcessingRun {
    writes.start_candidate_run(owner, &run, None).await.unwrap()
}

pub(super) async fn finish_text(
    writes: &dyn TranscriptCandidateWrites,
    owner: &CandidateRunOwner,
    run: &ProcessingRun,
) -> CandidateSettlement {
    writes
        .finish_candidate_run(owner, &terminal(run, "completed"), &[run_segment(run)])
        .await
        .unwrap()
}

#[tokio::test]
async fn candidate_initialization_is_atomic_and_excludes_discarded_and_bounded_evidence() {
    let (_directory, path, pool, store) = library().await;
    let b = available_bundle("fresh", &["mic", "sys", "playback"], false);
    assert!(store.import(&b).await.unwrap());
    let candidate = store
        .create_transcript_candidate(&input("fresh", 0, &["sys", "mic"]))
        .await
        .unwrap();
    assert!(candidate.whole_recording);
    assert_eq!(candidate.state, CandidateState::Staging);
    let mic = owner(&candidate, "mic");
    let sys = owner(&candidate, "sys");
    let first = start(&store, &mic, attempt("fresh", "fresh-first", "mic")).await;
    assert_eq!(
        finish_text(&store, &mic, &first).await,
        CandidateSettlement::Staged(CandidateState::Staging)
    );
    assert_eq!(state(&pool, "fresh").await, (0, 0, false, false));
    assert!(member_ids(&pool, "fresh", "current").await.is_empty());
    assert!(member_ids(&pool, "fresh", "original").await.is_empty());

    let second = start(&store, &sys, attempt("fresh", "fresh-second", "sys")).await;
    sqlx::query(
        "CREATE TRIGGER fail_candidate_publication BEFORE INSERT ON transcript_members
         WHEN NEW.slot='original' BEGIN SELECT RAISE(ABORT,'rollback candidate'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(matches!(
        store
            .finish_candidate_run(
                &sys,
                &terminal(&second, "completed"),
                &[run_segment(&second)]
            )
            .await,
        Err(TranscriptCandidateError::Persistence(_))
    ));
    let inspection = store.transcript_candidate("fresh").await.unwrap().unwrap();
    assert_eq!(inspection.sources[1].status.as_deref(), Some("running"));
    assert!(
        store
            .candidate_run_segments(&sys, &second.id)
            .await
            .unwrap()
            .unwrap()
            .is_empty()
    );
    assert_eq!(state(&pool, "fresh").await, (0, 0, false, false));
    assert!(member_ids(&pool, "fresh", "current").await.is_empty());
    sqlx::query("DROP TRIGGER fail_candidate_publication")
        .execute(&pool)
        .await
        .unwrap();

    let reopened = open_existing(&path).await.unwrap();
    let other = SqliteStore::new(reopened.clone());
    assert_eq!(
        finish_text(&other, &sys, &second).await,
        CandidateSettlement::Initialized { revision: 1 }
    );
    let selected = ["fresh-first-text", "fresh-second-text"];
    assert_eq!(member_ids(&pool, "fresh", "current").await, selected);
    assert_eq!(member_ids(&pool, "fresh", "original").await, selected);
    assert!(store.transcript_candidate("fresh").await.unwrap().is_none());
    assert_eq!(state(&pool, "fresh").await, (1, 0, false, false));

    let experiment = store
        .create_transcript_candidate(&input("fresh", 1, &["mic"]))
        .await
        .unwrap();
    let owner = owner(&experiment, "mic");
    let run = start(&store, &owner, attempt("fresh", "discarded-mic", "mic")).await;
    assert_eq!(
        finish_text(&store, &owner, &run).await,
        CandidateSettlement::Staged(CandidateState::Ineligible)
    );
    assert!(discard_preview(&store, "fresh", &experiment.id).await);

    // Even direct completed marked inserts cannot trigger sync. A later
    // unmarked settlement invokes the bridge and must ignore discarded runs.
    let mut inserted = completed("fresh", "direct-marked", Some("fresh-mic"), None, 3);
    inserted.configuration[TRANSCRIPT_CANDIDATE_KEY] = json!(owner);
    seed_run(&pool, &inserted, true).await;
    assert_eq!(state(&pool, "fresh").await, (1, 0, false, false));
    let mut excerpt = completed("fresh", "legacy-excerpt", Some("fresh-mic"), None, 4);
    excerpt.configuration["request"]["duration_ms"] = json!(1);
    begin(&store, &excerpt).await;
    store
        .finish(&excerpt, &[run_segment(&excerpt)])
        .await
        .unwrap();
    assert_eq!(member_ids(&pool, "fresh", "current").await, selected);
    assert_eq!(member_ids(&pool, "fresh", "original").await, selected);
    assert_eq!(state(&pool, "fresh").await, (1, 0, false, false));

    let legacy = completed("fresh", "unmarked", Some("fresh-mic"), None, 5);
    begin(&store, &legacy).await;
    store
        .finish(&legacy, &[run_segment(&legacy)])
        .await
        .unwrap();
    assert_eq!(member_ids(&pool, "fresh", "current").await, selected);
    assert_eq!(state(&pool, "fresh").await, (1, 0, false, false));
    assert!(
        store
            .detail("fresh")
            .await
            .unwrap()
            .unwrap()
            .runs
            .iter()
            .any(|run| run.id == "unmarked")
    );
    let inserted = completed("fresh", "unmarked-insert", Some("fresh-mic"), None, 6);
    seed_run(&pool, &inserted, true).await;
    assert_eq!(member_ids(&pool, "fresh", "current").await, selected);
    assert_eq!(state(&pool, "fresh").await, (1, 0, false, false));
    assert_eq!(member_ids(&pool, "fresh", "original").await, selected);
}

#[tokio::test]
async fn mixed_import_and_inflight_correction_survive_experiment_empty_and_stale_results() {
    let (_directory, _path, pool, store) = library().await;
    assert!(
        store
            .import(&available_bundle("saved", &["mic", "sys"], true))
            .await
            .unwrap()
    );
    let library = LibraryService::new(
        Arc::new(store.clone()),
        Arc::new(store.clone()),
        Arc::new(jesinia_infrastructure::artifacts::MacParakeetArtifacts),
    );
    let original = member_ids(&pool, "saved", "original").await;
    let experiment = store
        .create_transcript_candidate(&input("saved", 0, &["mic"]))
        .await
        .unwrap();
    let mic = owner(&experiment, "mic");
    let run = start(&store, &mic, attempt("saved", "mic-experiment", "mic")).await;
    assert_eq!(
        finish_text(&store, &mic, &run).await,
        CandidateSettlement::Staged(CandidateState::Ineligible)
    );
    let queries: &dyn TranscriptCandidateQueries = &store;
    assert_eq!(
        queries
            .candidate_run_segments(&mic, &run.id)
            .await
            .unwrap()
            .unwrap()[0]
            .id,
        "mic-experiment-text"
    );
    assert_eq!(member_ids(&pool, "saved", "current").await, original);
    assert!(discard_preview(&store, "saved", &experiment.id).await);

    let candidate = store
        .create_transcript_candidate(&input("saved", 0, &["mic", "sys"]))
        .await
        .unwrap();
    let mic = owner(&candidate, "mic");
    let sys = owner(&candidate, "sys");
    let first = start(&store, &mic, attempt("saved", "empty-mic", "mic")).await;
    let second = start(&store, &sys, attempt("saved", "empty-sys", "sys")).await;
    assert_eq!(
        store
            .finish_candidate_run(&mic, &terminal(&first, "completed"), &[])
            .await
            .unwrap(),
        CandidateSettlement::Staged(CandidateState::Staging)
    );
    let mut blank = run_segment(&second);
    blank.text = "\u{2003}".into();
    assert_eq!(
        store
            .finish_candidate_run(&sys, &terminal(&second, "completed"), &[blank])
            .await
            .unwrap(),
        CandidateSettlement::Staged(CandidateState::Ineligible)
    );
    assert_eq!(member_ids(&pool, "saved", "current").await, original);
    assert!(discard_preview(&store, "saved", &candidate.id).await);

    let candidate = store
        .create_transcript_candidate(&input("saved", 0, &["mic", "sys"]))
        .await
        .unwrap();
    let mic = owner(&candidate, "mic");
    let sys = owner(&candidate, "sys");
    let first = start(&store, &mic, attempt("saved", "stale-mic", "mic")).await;
    let second = start(&store, &sys, attempt("saved", "stale-sys", "sys")).await;
    finish_text(&store, &mic, &first).await;
    let correction = edit(
        "accepted-text",
        "saved-import",
        "text",
        Some("my accepted words"),
    );
    assert!(store.correct(&correction, 0, None).await.unwrap());
    assert!(store.rename("saved", "My saved title").await.unwrap());
    assert_eq!(
        finish_text(&store, &sys, &second).await,
        CandidateSettlement::Staged(CandidateState::Stale)
    );

    assert_eq!(member_ids(&pool, "saved", "original").await, original);
    assert_eq!(member_ids(&pool, "saved", "current").await, original);
    let detail = library.show("saved").await.unwrap();
    assert_eq!(detail.recording.title(), "My saved title");
    assert_eq!(detail.corrections.len(), 1);
    assert!(
        library
            .export_text("saved")
            .await
            .unwrap()
            .contains("my accepted words")
    );
    assert_eq!(library.list(Some("accepted words")).await.unwrap().len(), 1);
    assert!(library.list(Some("experiment")).await.unwrap().is_empty());
    assert!(library.list(Some("stale-sys")).await.unwrap().is_empty());
    assert!(
        store
            .recording_list_entry("saved", Some("accepted words"))
            .await
            .unwrap()
            .unwrap()
            .matches_search
    );
    assert_eq!(state(&pool, "saved").await, (1, 1, false, false));

    assert!(discard_preview(&store, "saved", &candidate.id).await);
    let candidate = store
        .create_transcript_candidate(&input("saved", 1, &["mic", "sys"]))
        .await
        .unwrap();
    let mic = owner(&candidate, "mic");
    let sys = owner(&candidate, "sys");
    let first = start(&store, &mic, attempt("saved", "preview-mic", "mic")).await;
    let second = start(&store, &sys, attempt("saved", "preview-sys", "sys")).await;
    finish_text(&store, &mic, &first).await;
    assert_eq!(
        finish_text(&store, &sys, &second).await,
        CandidateSettlement::Staged(CandidateState::Ready)
    );
    assert_eq!(member_ids(&pool, "saved", "current").await, original);
    assert_eq!(member_ids(&pool, "saved", "original").await, original);
    assert_eq!(state(&pool, "saved").await, (1, 1, false, false));
}

#[tokio::test]
async fn candidate_ownership_survives_restart_and_arbitrates_retry_cancel_and_discard() {
    let (_directory, path, pool, store) = library().await;
    assert!(
        store
            .import(&available_bundle("recover", &["mic", "sys"], false))
            .await
            .unwrap()
    );
    let pool2 = open_existing(&path).await.unwrap();
    let other = SqliteStore::new(pool2.clone());
    let input = input("recover", 0, &["mic", "sys"]);
    let (a, b) = tokio::join!(
        store.create_transcript_candidate(&input),
        other.create_transcript_candidate(&input)
    );
    let candidate = match (a, b) {
        (Ok(candidate), Err(TranscriptCandidateError::Conflict(_)))
        | (Err(TranscriptCandidateError::Conflict(_)), Ok(candidate)) => candidate,
        result => panic!("expected one owner: {result:?}"),
    };
    let mic = owner(&candidate, "mic");
    let sys = owner(&candidate, "sys");
    let retained = start(&store, &mic, attempt("recover", "retained", "mic")).await;
    finish_text(&store, &mic, &retained).await;
    let abandoned = start(&store, &sys, attempt("recover", "abandoned", "sys")).await;
    let duplicate = attempt("recover", "duplicate", "sys");
    assert!(matches!(
        other.start_candidate_run(&sys, &duplicate, None).await,
        Err(TranscriptCandidateError::Conflict(_))
    ));
    assert!(other.run("duplicate").await.unwrap().is_none());
    // Legacy settlement rejects a candidate attempt even if its caller
    // supplied an unmarked copy of the owned run.
    let mut unmarked = terminal(&abandoned, "completed");
    unmarked
        .configuration
        .as_object_mut()
        .unwrap()
        .remove(TRANSCRIPT_CANDIDATE_KEY);
    assert!(
        other
            .finish(&unmarked, &[run_segment(&unmarked)])
            .await
            .is_err()
    );
    pool.close().await;
    pool2.close().await;

    let pool = open_existing(&path).await.unwrap();
    let store = SqliteStore::new(pool.clone());
    let other = SqliteStore::new(open_existing(&path).await.unwrap());
    let after_restart = other
        .transcript_candidate("recover")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_restart.id, candidate.id);
    assert_eq!(after_restart.sources[0].run_id.as_deref(), Some("retained"));
    assert_eq!(after_restart.sources[1].status.as_deref(), Some("running"));
    assert!(
        other
            .interrupt(&terminal(&abandoned, "interrupted"))
            .await
            .unwrap()
    );
    let mut mismatch = attempt("recover", "bad-retry", "sys");
    mismatch.configuration["request"]["duration_ms"] = json!(3);
    assert!(matches!(
        other
            .start_candidate_run(&sys, &mismatch, Some("abandoned"))
            .await,
        Err(TranscriptCandidateError::Conflict(_))
    ));
    mismatch.configuration["request"]["duration_ms"] = json!(null);
    mismatch.model_revision = "v2".into();
    assert!(matches!(
        other
            .start_candidate_run(&sys, &mismatch, Some("abandoned"))
            .await,
        Err(TranscriptCandidateError::Conflict(_))
    ));
    let a = attempt("recover", "retry-a", "sys");
    let b = attempt("recover", "retry-b", "sys");
    let (a, b) = tokio::join!(
        store.start_candidate_run(&sys, &a, Some("abandoned")),
        other.start_candidate_run(&sys, &b, Some("abandoned"))
    );
    let retry = match (a, b) {
        (Ok(run), Err(TranscriptCandidateError::Conflict(_)))
        | (Err(TranscriptCandidateError::Conflict(_)), Ok(run)) => run,
        result => panic!("expected one retry: {result:?}"),
    };
    assert_eq!(retry.configuration["retry_of_run_id"], "abandoned");
    assert!(
        other
            .request_cancellation(&retry.id, "cancel")
            .await
            .unwrap()
    );
    assert!(matches!(
        store
            .finish_candidate_run(&sys, &terminal(&retry, "completed"), &[run_segment(&retry)])
            .await,
        Err(TranscriptCandidateError::Conflict(_))
    ));
    store
        .finish_candidate_run(&sys, &terminal(&retry, "interrupted"), &[])
        .await
        .unwrap();
    let failed = store
        .start_candidate_run(&sys, &attempt("recover", "failed", "sys"), Some(&retry.id))
        .await
        .unwrap();
    assert_eq!(
        store
            .finish_candidate_run(&sys, &terminal(&failed, "failed"), &[])
            .await
            .unwrap(),
        CandidateSettlement::Staged(CandidateState::Staging)
    );
    let active = store
        .start_candidate_run(&sys, &attempt("recover", "late", "sys"), Some(&failed.id))
        .await
        .unwrap();
    assert!(!discard_preview(&other, "recover", "stale-id").await);
    assert!(discard_preview(&other, "recover", &candidate.id).await);
    assert!(
        store
            .control_state(&active.id)
            .await
            .unwrap()
            .unwrap()
            .cancellation_requested_at
            .is_some()
    );
    let replacement = other.create_transcript_candidate(&input).await.unwrap();
    assert_ne!(replacement.id, candidate.id);
    assert!(
        store
            .finish_candidate_run(
                &sys,
                &terminal(&active, "completed"),
                &[run_segment(&active)]
            )
            .await
            .is_err()
    );
    assert_eq!(
        store.run(&active.id).await.unwrap().unwrap().status,
        "interrupted"
    );
    assert_eq!(
        store.run(&retained.id).await.unwrap().unwrap().status,
        "completed"
    );
    assert!(
        store
            .candidate_run_segments(&mic, &retained.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(member_ids(&pool, "recover", "current").await.is_empty());
    assert!(member_ids(&pool, "recover", "original").await.is_empty());
    let mic = owner(&replacement, "mic");
    let sys = owner(&replacement, "sys");
    let kept = start(&other, &mic, attempt("recover", "replacement-mic", "mic")).await;
    finish_text(&other, &mic, &kept).await;
    let failed = start(
        &other,
        &sys,
        attempt("recover", "replacement-failed", "sys"),
    )
    .await;
    other
        .finish_candidate_run(&sys, &terminal(&failed, "failed"), &[])
        .await
        .unwrap();
    let retried = store
        .start_candidate_run(
            &sys,
            &attempt("recover", "replacement-sys", "sys"),
            Some(&failed.id),
        )
        .await
        .unwrap();
    assert_eq!(
        finish_text(&store, &sys, &retried).await,
        CandidateSettlement::Initialized { revision: 1 }
    );
    assert_eq!(
        member_ids(&pool, "recover", "original").await,
        ["replacement-mic-text", "replacement-sys-text"]
    );
    assert_eq!(
        member_ids(&pool, "recover", "current").await,
        ["replacement-mic-text", "replacement-sys-text"]
    );
}

#[tokio::test]
async fn populated_0010_upgrade_protects_import_empty_selection_and_ambiguous_history() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("upgrade.sqlite");
    create_empty(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    apply_through(&pool, 10).await;
    for (id, imported) in [
        ("imported", true),
        ("empty", false),
        ("ambiguous", false),
        ("unselected-import", false),
    ] {
        let mut b = available_bundle(id, &["mic"], imported);
        if id == "unselected-import" {
            b.recording.source_key = "macparakeet:source:fixture".into();
            b.recording.metadata["origin"] = json!("macparakeet_database_read_only");
        }
        seed_bundle(&pool, &b).await;
        if id == "empty" {
            seed_run(
                &pool,
                &completed(id, "legacy-empty", Some("empty-mic"), None, 1),
                false,
            )
            .await;
        }
        sqlx::query("INSERT INTO sync_legacy_transcript VALUES (?1, 1)")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
    // No selected transcript, but retained uncertainty blocks automatic fill.
    sqlx::query("UPDATE transcript_state SET history_ambiguous=1 WHERE recording_id='ambiguous'")
        .execute(&pool)
        .await
        .unwrap();
    let raw = evidence(&pool).await;
    let store = SqliteStore::new(pool.clone());
    let mut selections = Vec::new();
    for id in ["imported", "empty", "ambiguous", "unselected-import"] {
        selections.push((
            id,
            store.transcript_selection(id).await.unwrap().unwrap(),
            member_ids(&pool, id, "current").await,
            member_ids(&pool, id, "original").await,
        ));
    }
    pool.close().await;
    migrate(&path).await.unwrap();
    migrate(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    let store = SqliteStore::new(pool.clone());
    assert_eq!(evidence(&pool).await, raw);
    assert!(matches!(
        library_schema(&path).await.unwrap(),
        LibrarySchema::Ready
    ));
    assert_eq!(selections[1].1.current, TranscriptAvailability::Empty);
    assert_eq!(selections[1].1.original, TranscriptAvailability::Absent);
    for (id, selection, current, original) in selections {
        assert_eq!(
            store.transcript_selection(id).await.unwrap().unwrap(),
            selection
        );
        let candidate = store
            .create_transcript_candidate(&input(id, selection.revision, &["mic"]))
            .await
            .unwrap();
        let owner = owner(&candidate, "mic");
        let run = start(&store, &owner, attempt(id, &format!("new-{id}"), "mic")).await;
        assert_eq!(
            finish_text(&store, &owner, &run).await,
            CandidateSettlement::Staged(CandidateState::Ready)
        );
        assert_eq!(
            store.transcript_selection(id).await.unwrap().unwrap(),
            selection
        );
        assert_eq!(member_ids(&pool, id, "current").await, current);
        assert_eq!(member_ids(&pool, id, "original").await, original);
    }
}

#[tokio::test]
async fn fresh_excerpt_empty_and_missing_plan_source_cannot_initialize_transcripts() {
    let (_directory, _path, pool, store) = library().await;
    for id in ["excerpt", "empty-source", "missing-source"] {
        let incomplete_plan = id == "missing-source";
        let mut b = available_bundle(id, &["mic"], false);
        if incomplete_plan {
            b.recording.metadata["meeting_finalization"] =
                json!({"track_ids": ["missing-source-mic", "not-yet-present"]});
        }
        assert!(store.import(&b).await.unwrap());
        let candidate = store
            .create_transcript_candidate(&input(id, 0, &["mic"]))
            .await
            .unwrap();
        assert_eq!(candidate.whole_recording, !incomplete_plan);
        let owner = owner(&candidate, "mic");
        let mut run = attempt(id, &format!("{id}-run"), "mic");
        if id == "excerpt" {
            run.configuration["request"]["duration_ms"] = json!(30);
        }
        let run = start(&store, &owner, run).await;
        let segments = if id == "empty-source" {
            vec![]
        } else {
            vec![run_segment(&run)]
        };
        assert_eq!(
            store
                .finish_candidate_run(&owner, &terminal(&run, "completed"), &segments)
                .await
                .unwrap(),
            CandidateSettlement::Staged(CandidateState::Ineligible)
        );
        assert!(member_ids(&pool, id, "current").await.is_empty());
        assert!(member_ids(&pool, id, "original").await.is_empty());
    }
}
