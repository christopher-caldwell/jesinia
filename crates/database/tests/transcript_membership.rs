use std::{borrow::Cow, sync::Arc};

#[path = "fixtures/discard_preview.rs"]
mod discard_preview;
use discard_preview::discard_preview;

use jesinia_application::{
    LibraryQueries, LibraryService, LibraryWrites, RecordingListEntryQueries,
    jobs::ProcessingQueries,
    processing::RunWrites,
    speakers::SpeakerWrites,
    transcripts::{
        CandidateSettlement, CandidateState, TranscriptAvailability, TranscriptCandidateQueries,
        TranscriptCandidateWrites, TranscriptSelectionQueries,
    },
};
use jesinia_database::{
    LibrarySchema, SqliteStore, create_empty, library_schema, migrate, open_existing,
};
use jesinia_domain::{
    AudioTrack, Correction, ImportBundle, ProcessingRun, Recording, SpeakerProfile, TrackKind,
    TranscriptSegment,
    corrections::{SpeakerOverride, resolve},
};
use serde_json::json;

use sqlx::{
    Row, SqlitePool,
    migrate::{Migration, Migrator},
};

async fn apply_through(pool: &SqlitePool, version: i64) {
    let migrations = sqlx::migrate!("./migrations");
    Migrator {
        migrations: Cow::Owned(
            migrations
                .iter()
                .filter(|m| m.version <= version)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(pool)
    .await
    .unwrap();
}

fn bundle(id: &str, sources: &[&str], with_import: bool) -> ImportBundle {
    ImportBundle {
        recording: Recording {
            id: id.into(),
            source_key: format!("test:{id}"),
            source_kind: "meeting".into(),
            source_title: format!("Source {id}"),
            title_override: Some(format!("Override {id}")),
            generated_title: None,
            created_at: "2026-12-28".into(),
            duration_ms: Some(10),
            metadata: json!({}),
        },
        original: json!({"synthetic": true}),
        tracks: sources
            .iter()
            .map(|source| AudioTrack {
                id: format!("{id}-{source}"),
                recording_id: id.into(),
                kind: match *source {
                    "playback" => TrackKind::Playback,
                    "sys" => TrackKind::System,
                    _ => TrackKind::Microphone,
                },
                path: "/fixture/no-file".into(),
                start_offset_ms: None,
                sample_rate: None,
                duration_ms: None,
                available: *source != "sys",
                size_bytes: None,
                modified_unix_ms: None,
                provenance: json!({}),
            })
            .collect(),
        segments: if with_import {
            vec![segment(
                id,
                &format!("import:{id}"),
                None,
                &format!("{id}-import"),
            )]
        } else {
            vec![]
        },
        warnings: vec![],
    }
}

fn segment(recording: &str, run: &str, track: Option<&str>, id: &str) -> TranscriptSegment {
    TranscriptSegment {
        id: id.into(),
        recording_id: recording.into(),
        run_id: run.into(),
        track_id: track.map(str::to_owned),
        ordinal: 0,
        start_ms: None,
        end_ms: None,
        text: format!("raw {id}"),
        speaker_claim: Some("anonymous".into()),
        evidence: json!({}),
    }
}

fn completed(
    recording: &str,
    id: &str,
    track: Option<&str>,
    group: Option<(&str, &[&str])>,
    second: u32,
) -> ProcessingRun {
    let group = group.map(|(id, tracks)| json!({"id": id, "track_ids": tracks}));
    ProcessingRun {
        id: id.into(),
        recording_id: recording.into(),
        kind: "transcription".into(),
        status: "completed".into(),
        model: "fixture".into(),
        model_revision: "v1".into(),
        started_at: "2026-12-28T12:00:00Z".into(),
        completed_at: Some(format!("2026-12-28T12:00:{second:02}Z")),
        configuration: json!({
            "track": {"id": track},
            "request": {"start_ms": 0, "duration_ms": null},
            "publication_group": group
        }),
        result: json!({}),
        error: None,
    }
}

fn run_segment(run: &ProcessingRun) -> TranscriptSegment {
    segment(
        &run.recording_id,
        &run.id,
        run.configuration["track"]["id"].as_str(),
        &format!("{}-text", run.id),
    )
}

async fn seed_segment(pool: &SqlitePool, row: &TranscriptSegment) {
    sqlx::query("INSERT INTO segments VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
        .bind(&row.id)
        .bind(&row.recording_id)
        .bind(&row.run_id)
        .bind(row.start_ms)
        .bind(row.ordinal as i64)
        .bind(serde_json::to_string(row).unwrap())
        .execute(pool)
        .await
        .unwrap();
}

async fn seed_bundle(pool: &SqlitePool, b: &ImportBundle) {
    let r = &b.recording;
    sqlx::query(
        "INSERT INTO recordings(id, source_key, source_kind, source_title, title_override,
         created_at, duration_ms, metadata, original, generated_title)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'Generated fixture title')",
    )
    .bind(&r.id)
    .bind(&r.source_key)
    .bind(&r.source_kind)
    .bind(&r.source_title)
    .bind(&r.title_override)
    .bind(&r.created_at)
    .bind(r.duration_ms)
    .bind(r.metadata.to_string())
    .bind(b.original.to_string())
    .execute(pool)
    .await
    .unwrap();
    for t in &b.tracks {
        sqlx::query("INSERT INTO tracks VALUES (?1, ?2, ?3)")
            .bind(&t.id)
            .bind(&t.recording_id)
            .bind(serde_json::to_string(t).unwrap())
            .execute(pool)
            .await
            .unwrap();
    }
    for s in &b.segments {
        seed_segment(pool, s).await;
    }
}

async fn seed_run(pool: &SqlitePool, run: &ProcessingRun, with_text: bool) {
    sqlx::query("INSERT INTO runs VALUES (?1, ?2, ?3, ?4, ?5)")
        .bind(&run.id)
        .bind(&run.recording_id)
        .bind(&run.kind)
        .bind(&run.status)
        .bind(serde_json::to_string(run).unwrap())
        .execute(pool)
        .await
        .unwrap();
    if with_text {
        seed_segment(pool, &run_segment(run)).await;
    }
}

async fn begin(store: &SqliteStore, run: &ProcessingRun) {
    let mut active = run.clone();
    active.status = "running".into();
    active.completed_at = None;
    store.start(&active).await.unwrap();
}

fn edit(id: &str, segment_id: &str, action: &str, text: Option<&str>) -> Correction {
    Correction {
        id: id.into(),
        segment_id: segment_id.into(),
        profile_id: None,
        replacement_text: text.map(str::to_owned),
        action: action.into(),
        created_at: "2026-12-28".into(),
        batch: None,
    }
}

async fn evidence(pool: &SqlitePool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT json_array('recording', id, source_title, title_override, generated_title, metadata, original)
         FROM recordings
         UNION ALL SELECT json_array('track', id, recording_id, data) FROM tracks
         UNION ALL SELECT json_array('run', id, recording_id, kind, status, data) FROM runs
         UNION ALL SELECT json_array('segment', id, recording_id, run_id, ordinal, data) FROM segments
         UNION ALL SELECT json_array('edit', sequence, id, segment_id, profile_id, data) FROM corrections
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn scoped_ids(store: &SqliteStore, recording: &str) -> Vec<String> {
    store
        .detail(recording)
        .await
        .unwrap()
        .unwrap()
        .segments
        .into_iter()
        .map(|s| s.id)
        .collect()
}

async fn view_ids(pool: &SqlitePool, recording: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT id FROM current_transcript_segments WHERE recording_id = ?1
         ORDER BY start_ms IS NULL, start_ms, ordinal, id",
    )
    .bind(recording)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn legacy_scoped_ids(pool: &SqlitePool, recording: &str) -> Vec<String> {
    sqlx::query_scalar::<_, String>(include_str!("fixtures/legacy_scoped_segments.sql"))
        .bind(recording)
        .bind(None::<&str>)
        .bind(-1_i64)
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|data| serde_json::from_str::<TranscriptSegment>(&data).unwrap().id)
        .collect()
}

async fn legacy_list_ids(pool: &SqlitePool, search: &str) -> Vec<String> {
    sqlx::query(include_str!("fixtures/legacy_library_list.sql"))
        .bind(search)
        .map(|row| row.get("id"))
        .fetch_all(pool)
        .await
        .unwrap()
}

// Read the stored references independently of the production view.
async fn member_ids(pool: &SqlitePool, recording: &str, slot: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT id FROM (
             SELECT s.* FROM transcript_members m JOIN segments s
                 ON s.recording_id = m.recording_id AND s.id = m.segment_id
             WHERE m.recording_id = ?1 AND m.slot = ?2 AND m.kind = 'import'
             UNION ALL
             SELECT s.* FROM transcript_members m JOIN segments s
                 ON s.recording_id = m.recording_id AND s.run_id = m.run_id
             WHERE m.recording_id = ?1 AND m.slot = ?2 AND m.kind = 'run'
         ) ORDER BY start_ms IS NULL, start_ms, ordinal, id",
    )
    .bind(recording)
    .bind(slot)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn run_members(pool: &SqlitePool, recording: &str, slot: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT source_id FROM transcript_members
         WHERE recording_id = ?1 AND slot = ?2 AND kind = 'run' ORDER BY source_id",
    )
    .bind(recording)
    .bind(slot)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn state(pool: &SqlitePool, recording: &str) -> (i64, i64, bool, bool) {
    sqlx::query_as(
        "SELECT revision, correction_sequence, current_ambiguous, history_ambiguous
         FROM transcript_state WHERE recording_id = ?1",
    )
    .bind(recording)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn upgrade_from_populated_schema_8() {
    verify_upgrade(false).await;
}

#[tokio::test]
async fn upgrade_from_populated_schema_9() {
    verify_upgrade(true).await;
}

async fn verify_upgrade(stop_at_9: bool) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("transcripts.db");
    create_empty(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    apply_through(&pool, 8).await;
    for (id, sources, imported) in [
        ("mixed", &["mic", "sys", "playback"][..], true),
        ("whole", &["mic", "sys"], false),
        ("partial", &["mic", "sys"], false),
        ("waiting", &["mic", "sys"], true),
        ("empty", &["mic"], true),
        ("unknown", &["mic"], false),
        ("tied", &["mic"], false),
        ("undated", &["mic"], false),
        ("no-track", &["mic"], false),
        ("blank", &["mic"], false),
        ("whitespace", &["mic"], false),
        ("plan", &["mic"], false),
        ("asymmetric", &["mic", "sys"], false),
    ] {
        let mut b = bundle(id, sources, imported);
        if matches!(id, "blank" | "waiting") {
            b.recording.title_override = None;
        }
        if id == "plan" {
            b.recording.metadata["meeting_finalization"] =
                json!({"track_ids": ["plan-mic", "plan-missing"]});
        }
        seed_bundle(&pool, &b).await;
    }
    sqlx::query("UPDATE recordings SET generated_title = NULL WHERE id = 'blank'")
        .execute(&pool)
        .await
        .unwrap();

    for (recording, group, prefix, time) in [
        ("mixed", "old", "m", 1),
        // Insert in reverse completion order. Only Current follows run row IDs.
        ("whole", "latest-in-time", "late", 7),
        ("whole", "earliest-in-time", "early", 2),
        ("whole", "latest-in-insertion-order", "last", 5),
    ] {
        let mic = format!("{recording}-mic");
        let sys = format!("{recording}-sys");
        for (n, (track, expected)) in [
            (mic.as_str(), [mic.as_str(), sys.as_str()]),
            (sys.as_str(), [sys.as_str(), mic.as_str()]),
        ]
        .into_iter()
        .enumerate()
        {
            let run = completed(
                recording,
                &format!("{prefix}-{n}"),
                Some(track),
                Some((group, &expected)),
                time + n as u32,
            );
            seed_run(&pool, &run, true).await;
        }
    }
    for (recording, track, name, time) in [
        ("mixed", Some("mixed-mic"), "mix-new", 12),
        ("empty", Some("empty-mic"), "silent", 4),
        ("unknown", None, "unknown-earlier", 2),
        ("unknown", None, "unknown-latest", 3),
        ("tied", Some("tied-mic"), "tie-a", 4),
        ("tied", Some("tied-mic"), "tie-b", 4),
        ("undated", Some("undated-mic"), "dated", 5),
        ("undated", Some("undated-mic"), "undated-run", 6),
        ("no-track", Some("nonexistent"), "missing-source", 1),
        ("plan", Some("plan-mic"), "plan-run", 1),
    ] {
        let mut run = completed(recording, name, track, None, time);
        if name == "undated-run" {
            run.completed_at = None;
        }
        seed_run(&pool, &run, name != "silent").await;
    }
    let partial = completed(
        "partial",
        "partial-run",
        Some("partial-mic"),
        Some(("subset", &["partial-mic"])),
        10,
    );
    seed_run(&pool, &partial, true).await;
    let waiting = completed(
        "waiting",
        "waiting-run",
        Some("waiting-mic"),
        Some(("old", &["waiting-mic", "waiting-sys"])),
        10,
    );
    seed_run(&pool, &waiting, true).await;
    let asym_a = completed(
        "asymmetric",
        "asym-a",
        Some("asymmetric-mic"),
        Some(("asym", &["asymmetric-mic", "asymmetric-sys"])),
        10,
    );
    let asym_b = completed(
        "asymmetric",
        "asym-b",
        Some("asymmetric-sys"),
        Some(("asym", &["asymmetric-sys"])),
        11,
    );
    seed_run(&pool, &asym_a, true).await;
    seed_run(&pool, &asym_b, true).await;
    let mut excerpt = completed("blank", "excerpt", Some("blank-mic"), None, 0);
    excerpt.configuration["request"]["duration_ms"] = json!(4);
    seed_run(&pool, &excerpt, true).await;
    let whitespace = completed(
        "whitespace",
        "whitespace-run",
        Some("whitespace-mic"),
        None,
        1,
    );
    seed_run(&pool, &whitespace, false).await;
    let mut blank_text = run_segment(&whitespace);
    blank_text.text = "\t\u{00a0}\u{3000}".into();
    seed_segment(&pool, &blank_text).await;

    for row in [
        edit("import-unknown", "mixed-import", "unknown", None),
        edit("import-text", "mixed-import", "text", Some("retained edit")),
        edit("current-text", "mix-new-text", "text", Some("visible edit")),
    ] {
        seed_correction(&pool, &row).await;
    }
    let before = evidence(&pool).await;
    type UpgradeExpectation = (
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
        bool,
        bool,
    );
    let expected: &[UpgradeExpectation] = &[
        (
            "mixed",
            &["m-1-text", "mix-new-text"],
            &["mixed-import"],
            true,
            true,
        ),
        (
            "whole",
            &["last-0-text", "last-1-text"],
            &["early-0-text", "early-1-text"],
            false,
            false,
        ),
        ("partial", &["partial-run-text"], &[], true, true),
        (
            "waiting",
            &["waiting-import"],
            &["waiting-import"],
            false,
            false,
        ),
        ("empty", &[], &["empty-import"], true, true),
        ("unknown", &["unknown-latest-text"], &[], true, true),
        ("tied", &["tie-b-text"], &[], false, true),
        ("undated", &["undated-run-text"], &[], false, true),
        ("no-track", &["missing-source-text"], &[], true, true),
        ("blank", &[], &[], false, false),
        ("whitespace", &["whitespace-run-text"], &[], true, true),
        ("plan", &["plan-run-text"], &[], true, true),
        (
            "asymmetric",
            &["asym-a-text", "asym-b-text"],
            &[],
            true,
            true,
        ),
    ];
    for &(id, current, _, _, _) in expected {
        assert_eq!(
            legacy_scoped_ids(&pool, id).await,
            current,
            "schema 8 detail {id}"
        );
        assert_eq!(view_ids(&pool, id).await, current, "schema 8 view {id}");
    }
    assert!(matches!(
        library_schema(&path).await.unwrap(),
        LibrarySchema::NeedsMigration
    ));
    let searches = [
        "VISIBLE edit",
        "retained edit",
        "raw empty-import",
        "raw mix-new-text",
        "raw waiting-import",
        "raw early-0-text",
        "OVERRIDE mixed",
        "Generated fixture title",
        "Source mixed",
        "Source blank",
        "",
    ];
    let mut legacy_matches = Vec::new();
    for search in searches {
        legacy_matches.push((search, legacy_list_ids(&pool, search).await));
    }
    assert_eq!(legacy_matches[0].1, ["mixed"]);
    assert!(legacy_matches[1].1.is_empty());
    assert!(legacy_matches[2].1.is_empty());
    assert_eq!(
        legacy_list_ids(&pool, "Generated fixture title").await,
        ["waiting"]
    );
    assert_eq!(legacy_list_ids(&pool, "Source blank").await, ["blank"]);
    if !stop_at_9 {
        // A namespace conflict aborts the migration after its first DDL statements.
        // The version and the populated library must stay at the schema-8 checkpoint.
        sqlx::query("CREATE TABLE sync_legacy_transcript (injected INTEGER)")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        assert!(migrate(&path).await.is_err());
        assert!(matches!(
            library_schema(&path).await.unwrap(),
            LibrarySchema::NeedsMigration
        ));
        let pool = open_existing(&path).await.unwrap();
        assert_eq!(evidence(&pool).await, before);
        assert!(
        sqlx::query(
            "SELECT name FROM sqlite_schema WHERE name IN ('transcript_state', 'runs_recording_id')"
        )
        .fetch_all(&pool)
        .await
        .unwrap()
        .is_empty()
    );
        sqlx::query("DROP TABLE sync_legacy_transcript")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    } else {
        apply_through(&pool, 9).await;
        assert!(matches!(
            library_schema(&path).await.unwrap(),
            LibrarySchema::NeedsMigration
        ));
        assert_eq!(evidence(&pool).await, before);
        for &(id, current, original, current_ambiguous, history_ambiguous) in expected {
            assert_eq!(member_ids(&pool, id, "current").await, current);
            assert_eq!(member_ids(&pool, id, "original").await, original);
            assert_eq!(
                state(&pool, id).await,
                (
                    0,
                    if id == "mixed" { 3 } else { 0 },
                    current_ambiguous,
                    history_ambiguous
                )
            );
        }
        pool.close().await;
    }

    let cutover = if stop_at_9 {
        let pool = open_existing(&path).await.unwrap();
        apply_through(&pool, 11).await;
        assert_eq!(evidence(&pool).await, before);
        let snapshot = prepare_0011_cutover(&pool).await;
        pool.close().await;
        Some(snapshot)
    } else {
        None
    };
    let before = match &cutover {
        Some(snapshot) => &snapshot.raw,
        None => &before,
    };

    for _ in 0..2 {
        migrate(&path).await.unwrap();
        assert!(matches!(
            library_schema(&path).await.unwrap(),
            LibrarySchema::Ready
        ));
        let pool = open_existing(&path).await.unwrap();
        let store = SqliteStore::new(pool.clone());
        assert_eq!(&evidence(&pool).await, before);
        if let Some(snapshot) = &cutover {
            assert_eq!(&cutover_snapshot(&pool).await, snapshot);
            let saved = store
                .run("published-at-0011-attempt")
                .await
                .unwrap()
                .unwrap();
            let id = saved.configuration["transcript_candidate"]["candidate_id"]
                .as_str()
                .unwrap();
            let publication = store
                .current_candidate_publication("published-at-0011", id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(publication.revision, 1);
            assert_eq!(publication.current_revision, 1);
            assert!(
                sqlx::query_scalar::<_, String>(
                    "SELECT name FROM sqlite_schema WHERE name IN (
                     'transcript_completed_run_insert', 'sync_legacy_transcript_membership',
                     'sync_legacy_transcript', 'transcript_legacy_sync_scope',
                     'transcript_full_runs', 'transcript_legacy_eligible_runs',
                     'transcript_import_members', 'transcript_legacy_current_members',
                     'transcript_source_tracks', 'transcript_cohort_runs',
                     'transcript_complete_cohorts', 'transcript_first_cohort',
                     'transcript_original_candidates', 'transcript_legacy_ambiguity'
                 )"
                )
                .fetch_all(&pool)
                .await
                .unwrap()
                .is_empty()
            );
            let held = store
                .transcript_candidate("held-at-0011")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(held.state, CandidateState::Ready);
            let owner = transcript_candidates::owner(&held, "mic");
            let preview = store
                .candidate_run_segments(&owner, "held-at-0011-attempt")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(preview[0].id, "held-at-0011-attempt-text");
            assert_eq!(
                scoped_ids(&store, "held-at-0011").await,
                ["held-at-0011-import"]
            );
            for term in ["held-at-0011-import", "held-at-0011-attempt-text"] {
                let matches = store.list(Some(term)).await.unwrap();
                assert_eq!(matches.len(), usize::from(term.ends_with("import")));
            }
        }
        for &(id, current, original, current_ambiguous, history_ambiguous) in expected {
            assert_eq!(
                scoped_ids(&store, id).await,
                current,
                "upgraded detail {id}"
            );
            assert_eq!(view_ids(&pool, id).await, current, "upgraded view {id}");
            assert_eq!(
                member_ids(&pool, id, "current").await,
                current,
                "materialized Current {id}"
            );
            assert_eq!(
                member_ids(&pool, id, "original").await,
                original,
                "Original {id}"
            );
            let correction_sequence = if id == "mixed" { 3 } else { 0 };
            assert_eq!(
                state(&pool, id).await,
                (0, correction_sequence, current_ambiguous, history_ambiguous),
                "state {id}"
            );
            let raw = store.original_transcript(id).await.unwrap().unwrap();
            assert_eq!(
                store.transcript_selection(id).await.unwrap(),
                Some(raw.selection)
            );
            assert_eq!(raw.selection.revision, 0);
            assert_eq!(raw.selection.correction_sequence, correction_sequence);
            assert_eq!(raw.selection.current_ambiguous, current_ambiguous);
            assert_eq!(raw.selection.history_ambiguous, history_ambiguous);
            let current_status = match (id, current.is_empty()) {
                ("empty", true) => TranscriptAvailability::Empty,
                (_, true) => TranscriptAvailability::Absent,
                (_, false) => TranscriptAvailability::HasSegments,
            };
            assert_eq!(raw.selection.current, current_status, "{id}");
            if original.is_empty() {
                assert_eq!(
                    raw.selection.original,
                    TranscriptAvailability::Absent,
                    "{id}"
                );
                assert!(raw.segments.is_none(), "{id}");
            } else {
                assert_eq!(
                    raw.selection.original,
                    TranscriptAvailability::HasSegments,
                    "{id}"
                );
                let segments = raw.segments.unwrap();
                let mut ids: Vec<_> = segments.iter().map(|seg| seg.id.as_str()).collect();
                ids.sort_unstable();
                let mut expected_ids = original.to_vec();
                expected_ids.sort_unstable();
                assert_eq!(ids, expected_ids, "{id}");
                for segment in segments {
                    assert_eq!(segment.text, format!("raw {}", segment.id), "{id}");
                }
            }
        }
        assert_eq!(run_members(&pool, "empty", "current").await, ["silent"]);
        for (search, hits) in &legacy_matches {
            let list: Vec<_> = store
                .list(Some(search))
                .await
                .unwrap()
                .into_iter()
                .map(|row| row.id)
                .collect();
            let mut expected_hits = hits.clone();
            if cutover.is_some() && search.is_empty() {
                expected_hits.extend(["held-at-0011".into(), "published-at-0011".into()]);
                expected_hits.sort_unstable();
            }
            assert_eq!(list, expected_hits, "{search}");
            for &(id, _, _, _, _) in expected {
                let row = store
                    .recording_list_entry(id, Some(search))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    row.matches_search,
                    hits.iter().any(|hit| hit == id),
                    "{id}, {search}"
                );
            }
        }
        let detail = store.detail("mixed").await.unwrap().unwrap();
        assert_eq!(detail.recording.title(), "Override mixed");
        let edits = resolve("mixed-import", &detail.corrections);
        assert_eq!(edits.speaker, Some(SpeakerOverride::Unknown));
        assert_eq!(edits.text.as_deref(), Some("retained edit"));
        assert_eq!(resolve("mix-new-text", &detail.corrections).speaker, None);
        let library = LibraryService::new(
            Arc::new(store.clone()),
            Arc::new(store.clone()),
            Arc::new(jesinia_infrastructure::artifacts::MacParakeetArtifacts),
        );
        let detail = library.show("mixed").await.unwrap();
        assert_eq!(detail.unmapped_corrected_segments, ["mixed-import"]);
        let export = library.export_text("mixed").await.unwrap();
        assert!(export.contains("visible edit"));
        assert!(!export.contains("retained edit"));
        assert!(library.export_text("empty").await.unwrap().is_empty());
        assert!(
            sqlx::query("PRAGMA foreign_key_check")
                .fetch_all(&pool)
                .await
                .unwrap()
                .is_empty()
        );
        pool.close().await;
    }
}

#[derive(Debug, PartialEq, Eq)]
struct CutoverSnapshot {
    raw: Vec<String>,
    selection_and_candidates: Vec<String>,
}

async fn cutover_snapshot(pool: &SqlitePool) -> CutoverSnapshot {
    CutoverSnapshot {
        raw: evidence(pool).await,
        selection_and_candidates: sqlx::query_scalar(
            "SELECT json_array('state', recording_id, revision, correction_sequence, current_ambiguous, history_ambiguous)
             FROM transcript_state
             UNION ALL SELECT json_array('member', recording_id, slot, kind, source_id)
             FROM transcript_members
             UNION ALL SELECT json_array('candidate', recording_id, id, base_revision, model, model_revision, whole_recording)
             FROM transcript_candidates
             UNION ALL SELECT json_array('source', recording_id, candidate_id, track_id, run_id, usable_full_source)
             FROM transcript_candidate_sources ORDER BY 1",
        )
        .fetch_all(pool)
        .await
        .unwrap(),
    }
}

async fn prepare_0011_cutover(pool: &SqlitePool) -> CutoverSnapshot {
    use transcript_candidates::{attempt, available_bundle, finish_text, input, owner, start};

    let store = SqliteStore::new(pool.clone());
    for id in ["published-at-0011", "held-at-0011"] {
        // Use the real compatibility import baseline on the pinned schema.
        seed_bundle(pool, &available_bundle(id, &["mic"], id == "held-at-0011")).await;
        sqlx::query("INSERT INTO sync_legacy_transcript VALUES (?1, 1)")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        let candidate = store
            .create_transcript_candidate(&input(id, 0, &["mic"]))
            .await
            .unwrap();
        let owner = owner(&candidate, "mic");
        let run = start(&store, &owner, attempt(id, &format!("{id}-attempt"), "mic")).await;
        // A pre-cutover candidate start also wrote this transitional group.
        sqlx::query(
            "UPDATE runs SET data = json_set(data, '$.configuration.publication_group',
                      json_object('id', ?2, 'track_ids', json_array(?3))) WHERE id = ?1",
        )
        .bind(&run.id)
        .bind(&candidate.id)
        .bind(&owner.track_id)
        .execute(pool)
        .await
        .unwrap();
        let outcome = finish_text(&store, &owner, &run).await;
        if id == "published-at-0011" {
            assert_eq!(outcome, CandidateSettlement::Initialized { revision: 1 });
            let saved = store.run(&run.id).await.unwrap().unwrap();
            assert_eq!(
                saved.configuration["transcript_initialization"]["run_ids"],
                json!([run.id])
            );
            assert_eq!(saved.configuration["publication_group"]["id"], candidate.id);
        } else {
            assert_eq!(outcome, CandidateSettlement::Staged(CandidateState::Ready));
            assert_eq!(
                store.transcript_candidate(id).await.unwrap().unwrap().id,
                candidate.id
            );
            assert_eq!(scoped_ids(&store, id).await, ["held-at-0011-import"]);
        }
    }

    let before = cutover_snapshot(pool).await;
    let schema = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    };
    let schema_before = schema().await;
    let migrations = sqlx::migrate!("./migrations");
    let mut injected: Vec<_> = migrations
        .iter()
        .filter(|m| m.version <= 12)
        .cloned()
        .collect();
    let cutover = injected.last_mut().unwrap();
    assert_eq!(cutover.version, 12);
    *cutover = Migration::new(
        cutover.version,
        cutover.description.clone(),
        cutover.migration_type,
        Cow::Owned(format!(
            "{}\nSELECT * FROM injected_cutover_failure;",
            cutover.sql
        )),
        cutover.no_tx,
    );
    let failure = Migrator {
        migrations: Cow::Owned(injected),
        ..Migrator::DEFAULT
    }
    .run(pool)
    .await
    .unwrap_err();
    assert!(
        failure.to_string().contains("injected_cutover_failure"),
        "{failure}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT max(version) FROM _sqlx_migrations")
            .fetch_one(pool)
            .await
            .unwrap(),
        11
    );
    assert_eq!(schema().await, schema_before);
    assert_eq!(cutover_snapshot(pool).await, before);
    before
}

#[tokio::test]
async fn new_library_publishes_membership_and_edits_atomically() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("transcripts.db");
    create_empty(&path).await.unwrap();
    migrate(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    let store = SqliteStore::new(pool.clone());

    sqlx::query(
        "CREATE TRIGGER block_members BEFORE INSERT ON transcript_members
         WHEN NEW.recording_id = 'atomic' BEGIN SELECT RAISE(ABORT, 'fixture rollback'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let b = bundle("atomic", &["mic"], true);
    assert!(store.import(&b).await.is_err());
    assert!(store.detail("atomic").await.unwrap().is_none());
    assert!(evidence(&pool).await.is_empty());
    assert!(
        sqlx::query("SELECT * FROM transcript_state WHERE recording_id = 'atomic'")
            .fetch_all(&pool)
            .await
            .unwrap()
            .is_empty()
    );
    sqlx::query("DROP TRIGGER block_members")
        .execute(&pool)
        .await
        .unwrap();
    assert!(store.import(&b).await.unwrap());
    assert!(!store.import(&b).await.unwrap());
    assert_eq!(
        member_ids(&pool, "atomic", "current").await,
        ["atomic-import"]
    );
    assert_eq!(
        member_ids(&pool, "atomic", "original").await,
        ["atomic-import"]
    );
    assert_eq!(state(&pool, "atomic").await, (0, 0, false, false));
    assert!(
        store
            .original_transcript("missing")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .transcript_selection("missing")
            .await
            .unwrap()
            .is_none()
    );
    assert!(store.rename("atomic", "Keep my title").await.unwrap());
    let mut empty_import = bundle("empty-import", &["mic"], false);
    empty_import.original = json!({"transcript":{"transcriptSegments":[],"transcript":""}});
    assert!(store.import(&empty_import).await.unwrap());
    let empty = store
        .original_transcript("empty-import")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(empty.selection.current, TranscriptAvailability::Absent);
    assert_eq!(empty.selection.original, TranscriptAvailability::Absent);
    assert!(empty.segments.is_none());
    assert_eq!(state(&pool, "empty-import").await, (0, 0, false, false));
    assert!(!store.import(&empty_import).await.unwrap());

    use transcript_candidates::{
        attempt, available_bundle, finish_text, input, owner, start, terminal,
    };
    assert!(
        store
            .import(&available_bundle("new", &["mic", "sys", "playback"], false))
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .transcript_selection("new")
            .await
            .unwrap()
            .unwrap()
            .current,
        TranscriptAvailability::Absent
    );
    let candidate = store
        .create_transcript_candidate(&input("new", 0, &["mic", "sys"]))
        .await
        .unwrap();
    let mic_owner = owner(&candidate, "mic");
    let sys_owner = owner(&candidate, "sys");
    let mic = start(&store, &mic_owner, attempt("new", "new-m", "mic")).await;
    assert_eq!(
        finish_text(&store, &mic_owner, &mic).await,
        CandidateSettlement::Staged(CandidateState::Staging)
    );
    assert!(member_ids(&pool, "new", "original").await.is_empty());
    assert!(member_ids(&pool, "new", "current").await.is_empty());
    assert_eq!(state(&pool, "new").await, (0, 0, false, false));
    let sys = start(&store, &sys_owner, attempt("new", "new-s", "sys")).await;
    let sys = terminal(&sys, "completed");

    sqlx::query(
        "CREATE TRIGGER fail_publish BEFORE INSERT ON transcript_members
         WHEN NEW.slot = 'current' AND NEW.source_id = 'new-s'
         BEGIN SELECT RAISE(ABORT, 'fixture rollback'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        store
            .finish_candidate_run(&sys_owner, &sys, &[run_segment(&sys)])
            .await
            .is_err()
    );
    let status: String = sqlx::query_scalar("SELECT status FROM runs WHERE id = 'new-s'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "running");
    assert!(
        sqlx::query("SELECT id FROM segments WHERE id = 'new-s-text'")
            .fetch_all(&pool)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(member_ids(&pool, "new", "original").await.is_empty());
    assert_eq!(state(&pool, "new").await, (0, 0, false, false));

    sqlx::query("DROP TRIGGER fail_publish")
        .execute(&pool)
        .await
        .unwrap();
    store
        .finish_candidate_run(&sys_owner, &sys, &[run_segment(&sys)])
        .await
        .unwrap();
    assert_eq!(
        member_ids(&pool, "new", "current").await,
        ["new-m-text", "new-s-text"]
    );
    assert_eq!(
        member_ids(&pool, "new", "original").await,
        ["new-m-text", "new-s-text"]
    );
    assert_eq!(state(&pool, "new").await, (1, 0, false, false));

    let candidate = store
        .create_transcript_candidate(&input("new", 1, &["mic"]))
        .await
        .unwrap();
    let mic_owner = owner(&candidate, "mic");
    let replacement = start(
        &store,
        &mic_owner,
        attempt("new", "experimental-mic", "mic"),
    )
    .await;
    let replacement = terminal(&replacement, "completed");
    let mut wrong_run = run_segment(&replacement);
    wrong_run.run_id = mic.id.clone();
    assert!(
        store
            .finish_candidate_run(&mic_owner, &replacement, &[wrong_run])
            .await
            .is_err()
    );
    assert_eq!(
        finish_text(&store, &mic_owner, &replacement).await,
        CandidateSettlement::Staged(CandidateState::Ineligible)
    );
    assert_eq!(
        member_ids(&pool, "new", "current").await,
        ["new-m-text", "new-s-text"]
    );
    assert_eq!(
        member_ids(&pool, "new", "original").await,
        ["new-m-text", "new-s-text"]
    );
    assert_eq!(state(&pool, "new").await, (1, 0, false, false));
    assert!(
        store
            .finish_candidate_run(&mic_owner, &replacement, &[])
            .await
            .is_err()
    );

    let wrong_recording = sqlx::query(
        "INSERT INTO transcript_members(recording_id, slot, kind, source_id)
         VALUES ('atomic', 'current', 'run', 'experimental-mic')",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(
        wrong_recording
            .as_database_error()
            .unwrap()
            .is_foreign_key_violation()
    );

    let unknown = edit("manual-unknown", "new-m-text", "unknown", None);
    assert!(store.correct(&unknown, 0, None).await.unwrap());
    let text = edit(
        "manual-text",
        "new-m-text",
        "text",
        Some("saved original edit"),
    );
    assert!(!store.correct(&text, 0, None).await.unwrap());
    assert_eq!(state(&pool, "new").await, (2, 1, false, false));
    sqlx::query(
        "CREATE TRIGGER fail_correction_context BEFORE UPDATE ON transcript_state
         WHEN NEW.correction_sequence > OLD.correction_sequence
         BEGIN SELECT RAISE(ABORT, 'fixture rollback'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(store.correct(&text, 1, None).await.is_err());
    assert_eq!(state(&pool, "new").await, (2, 1, false, false));
    sqlx::query("DROP TRIGGER fail_correction_context")
        .execute(&pool)
        .await
        .unwrap();
    assert!(store.correct(&text, 1, None).await.unwrap());
    assert_eq!(state(&pool, "new").await, (3, 2, false, false));
    assert_eq!(state(&pool, "atomic").await, (0, 0, false, false));
    pool.close().await;

    let reopened = open_existing(&path).await.unwrap();
    let store = SqliteStore::new(reopened.clone());
    assert_eq!(
        store
            .detail("atomic")
            .await
            .unwrap()
            .unwrap()
            .recording
            .title(),
        "Keep my title"
    );
    assert_eq!(state(&reopened, "new").await, (3, 2, false, false));
    let original = store.original_transcript("new").await.unwrap().unwrap();
    assert_eq!(original.selection.correction_sequence, 2);
    let original = original.segments.unwrap();
    assert_eq!(original[0].id, "new-m-text");
    assert_eq!(original[0].text, "raw new-m-text");
    assert_eq!(
        scoped_ids(&store, "new").await,
        member_ids(&reopened, "new", "current").await
    );
    let detail = store.detail("new").await.unwrap().unwrap();
    let correction = resolve("new-m-text", &detail.corrections);
    assert_eq!(correction.speaker, Some(SpeakerOverride::Unknown));
    assert_eq!(correction.text.as_deref(), Some("saved original edit"));
    assert_eq!(
        resolve("experimental-mic-text", &detail.corrections).text,
        None
    );

    let candidate = store
        .create_transcript_candidate(&input("atomic", 0, &["mic"]))
        .await
        .unwrap();
    let mic_owner = owner(&candidate, "mic");
    let silent = start(&store, &mic_owner, attempt("atomic", "atomic-empty", "mic")).await;
    assert_eq!(
        store
            .finish_candidate_run(&mic_owner, &terminal(&silent, "completed"), &[])
            .await
            .unwrap(),
        CandidateSettlement::Staged(CandidateState::Ineligible)
    );
    assert_eq!(scoped_ids(&store, "atomic").await, ["atomic-import"]);
    assert_eq!(
        member_ids(&reopened, "atomic", "original").await,
        ["atomic-import"]
    );
    assert_eq!(state(&reopened, "atomic").await, (0, 0, false, false));
    assert!(!store.import(&b).await.unwrap());

    store
        .create_profile(&SpeakerProfile {
            id: "synthetic-person".into(),
            name: "Synthetic person".into(),
            created_at: "2026-12-28".into(),
        })
        .await
        .unwrap();
    let mut assignment = edit("assignment", "experimental-mic-text", "assign", None);
    assignment.profile_id = Some("synthetic-person".into());
    assert!(store.correct(&assignment, 0, None).await.unwrap());
    assert_eq!(state(&reopened, "new").await, (4, 3, false, false));
    assert!(store.delete_profile("synthetic-person").await.unwrap());
    assert_eq!(state(&reopened, "new").await, (5, 3, false, false));
    let detail = store.detail("new").await.unwrap().unwrap();
    assert_eq!(
        resolve("experimental-mic-text", &detail.corrections).speaker,
        Some(SpeakerOverride::Unknown)
    );
}

#[tokio::test]
async fn scoped_projection_reads_long_transcript_by_member_keys() {
    const SEGMENTS: i64 = 4096;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("indexed.db");
    create_empty(&path).await.unwrap();
    migrate(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    let store = SqliteStore::new(pool.clone());
    for id in ["long", "unrelated"] {
        assert!(
            store
                .import(&bundle(id, &["mic"], id == "unrelated"))
                .await
                .unwrap()
        );
    }
    use transcript_candidates::{attempt, input, owner, start, terminal};
    let candidate = store
        .create_transcript_candidate(&input("long", 0, &["mic"]))
        .await
        .unwrap();
    let mic_owner = owner(&candidate, "mic");
    let run = start(&store, &mic_owner, attempt("long", "long-selected", "mic")).await;
    let segments: Vec<_> = (0..SEGMENTS)
        .rev()
        .map(|start| {
            let mut row = run_segment(&run);
            row.id = format!("long-line-{start:04}");
            row.text.clone_from(&row.id);
            row.start_ms = Some(start);
            row.end_ms = Some(start + 1);
            row
        })
        .collect();
    store
        .finish_candidate_run(&mic_owner, &terminal(&run, "completed"), &segments)
        .await
        .unwrap();
    // Populate history without publication. The direct status updates stand for
    // a future publication policy that retains completed attempts off Current.
    sqlx::query(
        "WITH RECURSIVE n(i) AS (
            VALUES (1) UNION ALL SELECT i + 1 FROM n WHERE i < 4096
         ) INSERT INTO runs(id, recording_id, kind, status, data)
         SELECT 'unrelated-' || i, 'unrelated', 'transcription', 'running', '{}' FROM n",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE runs SET status = 'completed' WHERE recording_id = 'unrelated'")
        .execute(&pool)
        .await
        .unwrap();
    let mut retained = completed("long", "retained", Some("long-mic"), None, 2);
    retained.status = "running".into();
    seed_run(&pool, &retained, true).await;
    sqlx::query("UPDATE runs SET status = 'completed' WHERE id = 'retained'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(legacy_scoped_ids(&pool, "long").await, ["retained-text"]);

    sqlx::query("ANALYZE").execute(&pool).await.unwrap();
    let run_query = include_str!("../src/runs/list.sql");
    let run_plan: Vec<String> = sqlx::query(&format!("EXPLAIN QUERY PLAN {run_query}"))
        .bind("long")
        .map(|row| row.get("detail"))
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(
        run_plan
            .iter()
            .any(|step| step.starts_with("SEARCH runs ") && step.contains("(recording_id=?)")),
        "{run_plan:?}"
    );
    // Assert the actual production query plans with a populated database.
    for (sql, parameter) in [
        (include_str!("../src/library/segments.sql"), Some("current")),
        (
            include_str!("../src/library/segments.sql"),
            Some("original"),
        ),
        (
            include_str!("../src/library/matches_search.sql"),
            Some("long-line-4095"),
        ),
        (
            include_str!("../src/library/transcript_selection.sql"),
            None,
        ),
    ] {
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut query = sqlx::query(&explain).bind("long");
        if let Some(parameter) = parameter {
            query = query.bind(parameter);
        }
        let rows: Vec<String> = query
            .map(|row| row.get("detail"))
            .fetch_all(&pool)
            .await
            .unwrap();
        let plan = rows.join("\n");
        for index in [
            "SEARCH m USING PRIMARY KEY (recording_id=? AND slot=? AND kind=?)",
            "segments_recording_id (recording_id=? AND id=?)",
            "segments_recording_run (recording_id=? AND run_id=?)",
        ] {
            assert!(plan.contains(index), "missing {index}\n{plan}");
        }
        assert!(
            !plan.contains("SCAN m ") && !plan.contains("SCAN s "),
            "{plan}"
        );
        assert!(!plan.contains("runs"), "{plan}");
        if sql.contains("current_transcript_search_text") {
            assert!(
                plan.contains("corrections_segment (segment_id=?)"),
                "{plan}"
            );
            assert!(!plan.contains("ORDER BY"), "{plan}");
        }
    }

    let ids: Vec<_> = segments.iter().rev().map(|s| s.id.clone()).collect();
    assert_eq!(scoped_ids(&store, "long").await, ids);
    assert_eq!(view_ids(&pool, "long").await, ids);
    let original = store.original_transcript("long").await.unwrap().unwrap();
    assert_eq!(original.segments.unwrap()[0].id, "long-line-0000");
    for (search, expected) in [
        ("long-line-4095", true),
        ("retained-text", false),
        ("long-import", false),
    ] {
        let global = store.list(Some(search)).await.unwrap();
        assert_eq!(
            global.first().map(|row| row.id.as_str()),
            expected.then_some("long")
        );
        assert_eq!(
            store
                .recording_list_entry("long", Some(search))
                .await
                .unwrap()
                .unwrap()
                .matches_search,
            expected
        );
    }
    pool.close().await;
}

#[path = "fixtures/transcript_candidates.rs"]
mod transcript_candidates;

#[path = "fixtures/transcript_decisions.rs"]
mod transcript_decisions;

/// Saves a correction the way any library version stores it. The current
/// adapter also expects columns that older fixtures do not have yet.
async fn seed_correction(pool: &SqlitePool, correction: &Correction) {
    sqlx::query("INSERT INTO corrections(id,segment_id,profile_id,data) VALUES(?1,?2,?3,?4)")
        .bind(&correction.id)
        .bind(&correction.segment_id)
        .bind(&correction.profile_id)
        .bind(serde_json::to_string(correction).unwrap())
        .execute(pool)
        .await
        .unwrap();
}
