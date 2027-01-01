use jesinia_application::{
    LibraryWrites,
    capture::CaptureSessionId,
    jobs::OWNERSHIP_PROTOCOL,
    processing::RunProcessingInput,
    processing_control::CONTROL_PROTOCOL,
    speakers::SpeakerWrites,
    storage::content::{ContentRetentionService, SetContentProtectionInput, inventory::*},
    transcripts::{
        CandidateDecision, CandidateRunOwner, CreateTranscriptCandidate, DecideCandidateInput,
        TranscriptCandidateWrites, TranscriptDecisionService, TranscriptSelectionQueries,
    },
};
use jesinia_database::{SqliteStore, create_empty, migrate, open_existing, open_read_only};
use jesinia_domain::{
    AudioTrack, Correction, ImportBundle, ProcessingRun, Recording, SpeakerProfile, TrackKind,
    TranscriptSegment, VoiceExample,
};
use serde_json::json;
use sqlx::SqlitePool;
use std::{path::PathBuf, sync::Arc};

const THEN: &str = "2026-01-01T00:00:00Z";
const A: &str = "8f174101-6819-4a71-848f-b763460461ce";
const B: &str = "8f174101-6819-4a71-848f-b763460461cf";

struct Library {
    _directory: tempfile::TempDir,
    database: PathBuf,
    pool: SqlitePool,
    store: Arc<SqliteStore>,
}

impl Library {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("fixture.db");
        create_empty(&database).await.unwrap();
        migrate(&database).await.unwrap();
        let pool = open_existing(&database).await.unwrap();
        let store = Arc::new(SqliteStore::new(pool.clone()));
        Self {
            _directory: directory,
            database,
            pool,
            store,
        }
    }
}

struct Seed {
    id: String,
    track: String,
}

async fn readonly_inventory(library: &Library) -> ContentInventoryService {
    ContentInventoryService::new(Arc::new(SqliteStore::new(
        open_read_only(&library.database).await.unwrap(),
    )))
}

async fn run_preview_with_segments(
    library: &Library,
    seed: &Seed,
    marker: &str,
    segment_count: usize,
) -> (String, i64) {
    let revision = library
        .store
        .transcript_selection(&seed.id)
        .await
        .unwrap()
        .unwrap()
        .revision;
    let candidate = library
        .store
        .create_transcript_candidate(&CreateTranscriptCandidate {
            recording_id: seed.id.clone(),
            expected_revision: revision,
            track_ids: vec![seed.track.clone()],
            model: "inventory-fixture".into(),
            model_revision: "1".into(),
        })
        .await
        .unwrap();
    let owner = CandidateRunOwner {
        candidate_id: candidate.id.clone(),
        track_id: seed.track.clone(),
    };
    let run_id = uuid::Uuid::new_v4().to_string();
    let request = RunProcessingInput {
        recording_id: seed.id.clone(),
        track_id: seed.track.clone(),
        model: "inventory-fixture".into(),
        start_ms: 0,
        duration_ms: None,
        word_timestamps: false,
    };
    let mut run = library
        .store
        .start_candidate_run(
            &owner,
            &ProcessingRun {
                id: run_id.clone(),
                recording_id: seed.id.clone(),
                kind: "transcription".into(),
                status: "running".into(),
                model: "inventory-fixture".into(),
                model_revision: "1".into(),
                started_at: THEN.into(),
                completed_at: None,
                error: None,
                result: json!(null),
                configuration: json!({"request":request,"track":{"id":seed.track},
            "ownership_protocol":OWNERSHIP_PROTOCOL,"control_protocol":CONTROL_PROTOCOL}),
            },
            None,
        )
        .await
        .unwrap();
    run.status = "completed".into();
    run.completed_at = Some(THEN.into());
    run.result = json!({"raw":[{"text":marker}],"intervals":[]});
    let segments: Vec<_> = (0..segment_count)
        .map(|ordinal| TranscriptSegment {
            id: format!("{run_id}-{ordinal:05}"),
            run_id: run_id.clone(),
            recording_id: seed.id.clone(),
            track_id: Some(seed.track.clone()),
            ordinal,
            start_ms: Some((ordinal as i64) * 1_000),
            end_ms: Some((ordinal as i64) * 1_000 + 999),
            text: marker.into(),
            speaker_claim: None,
            evidence: json!({}),
        })
        .collect();
    library
        .store
        .finish_candidate_run(&owner, &run, &segments)
        .await
        .unwrap();
    (candidate.id, revision)
}

const LONG_IMPORT_SEGMENTS: usize = 1_104;
const LONG_CURRENT_SEGMENTS: usize = 1_301;
const HISTORICAL_ROWS: i64 = 140;

async fn import_meeting(library: &Library, session: &str, segment_count: usize) -> Seed {
    let session = CaptureSessionId::parse(session).unwrap();
    let id = session.recording_id();
    let track = format!("track-{id}");
    // The inventory must work without opening the synthetic saved locator.
    let audio = AudioTrack {
        id: track.clone(),
        recording_id: id.clone(),
        kind: TrackKind::Microphone,
        path: "/synthetic/long-file-marker.caf".into(),
        start_offset_ms: Some(0),
        sample_rate: Some(16_000),
        duration_ms: Some(1_500_000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: json!({"ownership":"application_owned"}),
    };
    let run = format!("import:{id}");
    let segments = (0..segment_count)
        .map(|ordinal| TranscriptSegment {
            id: format!("old-{id}-{ordinal:05}"),
            recording_id: id.clone(),
            run_id: run.clone(),
            track_id: Some(track.clone()),
            ordinal,
            start_ms: Some((ordinal as i64) * 1_000),
            end_ms: Some((ordinal as i64) * 1_000 + 999),
            text: "long-import-marker".into(),
            speaker_claim: (ordinal == segment_count - 1).then(|| "long-speaker-marker".into()),
            evidence: json!({}),
        })
        .collect();
    library
        .store
        .import(&ImportBundle {
            recording: Recording {
                id: id.clone(),
                source_key: session.source_key(),
                source_kind: "meeting".into(),
                source_title: "long-title-marker".into(),
                title_override: None,
                generated_title: None,
                created_at: THEN.into(),
                duration_ms: audio.duration_ms,
                metadata: json!({"capture_mode":"meeting"}),
            },
            tracks: vec![audio],
            segments,
            original: json!({"rawTranscript":"long-snapshot-marker"}),
            warnings: vec![],
        })
        .await
        .unwrap();
    Seed { id, track }
}

async fn long_nested_evidence(library: &Library, seed: &Seed) {
    let mut tx = library.pool.begin().await.unwrap();
    let last = HISTORICAL_ROWS - 1;
    for index in 0..HISTORICAL_ROWS {
        let suffix = format!("{index:04}");
        let last_row = index == last;
        sqlx::query("INSERT INTO speaker_suggestions(id,recording_id,data) VALUES (?1,?2,?3)")
            .bind(format!("suggestion-{suffix}"))
            .bind(&seed.id)
            .bind(r#"{"text":"long-suggestion-marker"}"#)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO suggestion_resolutions(id,suggestion_id,profile_id,data) VALUES (?1,?2,?3,?4)")
            .bind(format!("resolution-{suffix}"))
            .bind(if last_row { format!("suggestion-{suffix}") } else { "suggestion-0000".into() })
            .bind(last_row.then_some("fixture-profile")).bind(r#"{"text":"long-resolution-marker"}"#)
            .execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO meeting_notes_revisions(id,recording_id,data) VALUES (?1,?2,?3)")
            .bind(format!("note-{suffix}"))
            .bind(&seed.id)
            .bind(if last_row {
                r#"{"notes":"long-note-marker","template":{"id":"long-template-marker"}}"#
            } else {
                r#"{"notes":"long-note-marker"}"#
            })
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO transcript_cleanup_versions(id,recording_id,data) VALUES (?1,?2,?3)",
        )
        .bind(format!("cleanup-{suffix}"))
        .bind(&seed.id)
        .bind(
            json!({
                "id": format!("cleanup-{suffix}"),
                "recording_id": seed.id,
                "rows": [{"cleaned_text": "long-cleanup-marker"}],
            })
            .to_string(),
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("INSERT INTO dictations(id,recording_id,data) VALUES (?1,?2,?3)")
            .bind(format!("receipt-{suffix}"))
            .bind(&seed.id)
            .bind(if last_row {
                r#"{"raw":"long-raw-marker","enhanced":"long-enhanced-marker"}"#
            } else {
                "{}"
            })
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO meeting_assistance_automatic(recording_id,finalization_id,kind,started_at,outcome)
            VALUES (?1,?2,'notes',?3,?4)").bind(&seed.id).bind(format!("claim-{suffix}"))
            .bind(THEN).bind((!last_row).then_some("completed")).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO runs(id,recording_id,kind,status,data) VALUES (?1,?2,'diarization',?3,?4)",
        )
        .bind(format!("zz-run-{suffix}"))
        .bind(&seed.id)
        .bind(if last_row { "interrupted" } else { "completed" })
        .bind(if last_row {
            r#"{"result":{"raw":[{"text":"long-run-marker"}]}}"#
        } else {
            "{}"
        })
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO transcript_candidate_decisions(recording_id,candidate_id,decision,
            expected_revision,resulting_revision,run_ids) VALUES (?1,?2,'discard',0,0,'[]')",
        )
        .bind(&seed.id)
        .bind(format!("discarded-{suffix}"))
        .execute(&mut *tx)
        .await
        .unwrap();
        let plan = format!("plan-{suffix}");
        let evidence =
            json!({"tracks":[{"track_id":seed.track,"detail":"long-journal-marker"}]}).to_string();
        sqlx::query(
            "INSERT INTO owned_audio_removal_plans(id,recording_id,evidence,digest)
            VALUES (?1,?2,?3,?4)",
        )
        .bind(&plan)
        .bind(&seed.id)
        .bind(&evidence)
        .bind("0".repeat(64))
        .execute(&mut *tx)
        .await
        .unwrap();
        if last_row {
            sqlx::query("INSERT INTO owned_audio_removal_intents
                (plan_id,recording_id,reviewed_digest,evidence,intended_at_ms,settled_at_ms,released_at_ms)
                VALUES (?1,?2,?3,?4,10,20,30)").bind(&plan).bind(&seed.id)
                .bind("0".repeat(64)).bind(&evidence).execute(&mut *tx).await.unwrap();
            sqlx::query(
                "UPDATE owned_audio_recovery_entries SET state = 'staged' WHERE plan_id = ?1",
            )
            .bind(&plan)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query("INSERT INTO owned_audio_payload_releases
                (plan_id,ordinal,original_parent,staging_parent,intended_at_ms,outcome,completed_at_ms)
                VALUES (?1,0,'{}','{}',20,'verified_unlink',30)")
                .bind(&plan).execute(&mut *tx).await.unwrap();
        }
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn complete_inventory_counts_late_scoped_evidence_and_distinguishes_true_zero() {
    let library = Library::new().await;
    let seed = import_meeting(&library, A, LONG_IMPORT_SEGMENTS).await;
    let decisions = TranscriptDecisionService::new(library.store.clone(), library.store.clone());
    for count in [3, LONG_CURRENT_SEGMENTS] {
        let (candidate_id, revision) =
            run_preview_with_segments(&library, &seed, "long-current-marker", count).await;
        decisions
            .decide_candidate(DecideCandidateInput {
                recording_id: seed.id.clone(),
                candidate_id,
                expected_revision: revision,
                decision: CandidateDecision::Accept,
            })
            .await
            .unwrap();
    }
    run_preview_with_segments(&library, &seed, "long-preview-marker", 1).await;
    let other = import_meeting(&library, B, 1).await;
    library
        .store
        .create_profile(&SpeakerProfile {
            id: "fixture-profile".into(),
            name: "long-profile-marker".into(),
            created_at: THEN.into(),
        })
        .await
        .unwrap();
    library
        .store
        .enroll(&VoiceExample {
            id: "fixture-example".into(),
            profile_id: "fixture-profile".into(),
            recording_id: seed.id.clone(),
            track_id: seed.track.clone(),
            start_ms: 0,
            end_ms: 3000,
            model: "synthetic".into(),
            revision: "1".into(),
            capture_domain: "microphone".into(),
            vector: vec![1.],
            verified_at: THEN.into(),
        })
        .await
        .unwrap();
    for (offset, action) in ["assign", "unknown", "undo"].into_iter().enumerate() {
        library
            .store
            .correct(
                &Correction {
                    id: format!("late-correction-{offset}"),
                    segment_id: format!("old-{}-{:05}", seed.id, LONG_IMPORT_SEGMENTS - 1),
                    profile_id: (offset != 1).then(|| "fixture-profile".into()),
                    replacement_text: Some("long-correction-marker".into()),
                    action: action.into(),
                    created_at: THEN.into(),
                    batch: None,
                },
                offset,
                None,
            )
            .await
            .unwrap();
    }
    ContentRetentionService::new(library.store.clone(), library.store.clone())
        .set_protection(SetContentProtectionInput {
            recording_id: seed.id.clone(),
            keep_indefinitely: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    long_nested_evidence(&library, &seed).await;
    let readonly = readonly_inventory(&library).await;

    let whole = ContentInventoryScope::WholeRecording;
    let quick = readonly.inspect(&seed.id, whole).await.unwrap();
    let exact = readonly.inspect_complete(&seed.id, whole).await.unwrap();
    let q = &quick.snapshot;
    let e = &exact.snapshot;
    assert_eq!(q.observed_revision, e.observed_revision);
    assert_eq!(q.count_lookahead, Some(CONTENT_INVENTORY_LOOKAHEAD));
    assert_eq!(e.count_lookahead, None);
    assert!(
        quick
            .dependencies
            .contains(&InventoryDependency::BoundedDatabaseCoverage)
    );
    assert!(
        !exact
            .dependencies
            .contains(&InventoryDependency::BoundedDatabaseCoverage)
    );
    for dependency in [
        InventoryDependency::RecordingProtection,
        InventoryDependency::LinkedEnrollment,
        InventoryDependency::UnfinishedAssistance,
        InventoryDependency::PendingTranscriptDecision,
    ] {
        assert!(quick.dependencies.contains(&dependency));
        assert!(exact.dependencies.contains(&dependency));
    }
    assert!(
        !quick
            .dependencies
            .contains(&InventoryDependency::TerminalJournalRetirement)
    );
    assert!(
        exact
            .dependencies
            .contains(&InventoryDependency::TerminalJournalRetirement)
    );

    assert_eq!(q.transcript.segments, CONTENT_INVENTORY_LOOKAHEAD);
    assert_eq!(
        e.transcript.segments,
        (LONG_IMPORT_SEGMENTS + LONG_CURRENT_SEGMENTS + 4) as u64
    );
    assert_eq!(e.transcript.imported_segments, LONG_IMPORT_SEGMENTS as u64);
    assert_eq!(
        e.transcript.segments_outside_current,
        (LONG_IMPORT_SEGMENTS + 4) as u64
    );
    assert_eq!(e.transcript.original_members, LONG_IMPORT_SEGMENTS as u64);
    assert_eq!(
        e.transcript.original_projected_segments,
        LONG_IMPORT_SEGMENTS as u64
    );
    assert_eq!(e.transcript.current_members, 1);
    assert_eq!(
        e.transcript.current_projected_segments,
        LONG_CURRENT_SEGMENTS as u64
    );
    assert_eq!(e.transcript.speaker_claim_segments, 1);
    assert_eq!(q.transcript.corrections, 0);
    assert_eq!(e.transcript.corrections, 3);
    assert_eq!(e.transcript.manual_unknown_rows, 1);
    assert_eq!(e.transcript.undo_rows, 1);
    assert_eq!(e.transcript.profile_linked_corrections, 2);
    assert_eq!(e.transcript.candidate_sources, 1);
    assert_eq!(e.transcript.candidate_attempt_slots, 1);
    assert_eq!(e.transcript.candidate_decisions, HISTORICAL_ROWS as u64 + 2);
    assert_eq!(e.transcript.accepted_decisions, 2);
    assert_eq!(q.runs.raw_result_envelopes, 3);
    assert_eq!(e.runs.raw_result_envelopes, 4);
    assert_eq!(e.runs.runs, HISTORICAL_ROWS as u64 + 3);
    assert_eq!(e.runs.diarization_attempts, HISTORICAL_ROWS as u64);
    assert_eq!(e.runs.failed_or_interrupted, 1);

    assert_eq!(q.derived.profile_linked_resolutions, 0);
    assert_eq!(e.derived.profile_linked_resolutions, 1);
    assert_eq!(e.derived.speaker_suggestions, HISTORICAL_ROWS as u64);
    assert_eq!(e.derived.suggestion_resolutions, HISTORICAL_ROWS as u64);
    assert!(!q.derived.notes_template_reference);
    assert!(e.derived.notes_template_reference);
    assert_eq!(e.derived.note_revisions, HISTORICAL_ROWS as u64);
    assert_eq!(q.derived.cleanup_versions, CONTENT_INVENTORY_LOOKAHEAD);
    assert_eq!(e.derived.cleanup_versions, HISTORICAL_ROWS as u64);
    assert_eq!(e.derived.assistance_claims, HISTORICAL_ROWS as u64);
    assert_eq!(e.derived.dictation_receipts, HISTORICAL_ROWS as u64);
    assert_eq!(q.derived.dictation_raw_copies, 0);
    assert_eq!(e.derived.dictation_raw_copies, 1);
    assert_eq!(e.derived.dictation_enhanced_copies, 1);
    assert_eq!(q.audio_journals.intents, 0);
    assert_eq!(e.audio_journals.reviewed_plans, HISTORICAL_ROWS as u64);
    assert_eq!(e.audio_journals.intents, 1);
    assert_eq!(e.audio_journals.released_intents, 1);
    assert_eq!(e.audio_journals.recovery_entries, 1);
    assert_eq!(e.audio_journals.release_rows, 1);
    assert_eq!(e.audio_journals.verified_unlinks, 1);
    assert_eq!(e.audio_journals.observed_absences, 0);
    assert_eq!(e.audio_journals.pending_release_rows, 0);

    let transcript = readonly
        .inspect_complete(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    assert_eq!(transcript.snapshot, exact.snapshot);
    assert!(
        !transcript
            .dependencies
            .contains(&InventoryDependency::TerminalJournalRetirement)
    );
    let other = readonly.inspect_complete(&other.id, whole).await.unwrap();
    assert_eq!(other.snapshot.transcript.segments, 1);
    assert_eq!(other.snapshot.transcript.corrections, 0);
    assert_eq!(other.snapshot.derived.note_revisions, 0);
    assert_eq!(other.snapshot.derived.cleanup_versions, 0);
    assert_eq!(other.snapshot.audio_journals.reviewed_plans, 0);
    assert!(other.dependencies.is_empty());
    let encoded = serde_json::to_string(&exact).unwrap();
    assert!(!encoded.contains("-marker"));

    let mut quick_samples = Vec::new();
    let mut exact_samples = Vec::new();
    for _ in 0..5 {
        let start = std::time::Instant::now();
        readonly.inspect(&seed.id, whole).await.unwrap();
        quick_samples.push(start.elapsed());
        let start = std::time::Instant::now();
        readonly.inspect_complete(&seed.id, whole).await.unwrap();
        exact_samples.push(start.elapsed());
    }
    quick_samples.sort_unstable();
    exact_samples.sort_unstable();
    println!(
        "long inventory: {} segments, quick median {:?}, complete median {:?}, complete response {} bytes",
        e.transcript.segments,
        quick_samples[2],
        exact_samples[2],
        encoded.len()
    );
}

#[tokio::test]
async fn inventory_queries_use_scoped_parent_and_child_indexes() {
    let library = Library::new().await;
    for (query, indexes) in [
        (
            include_str!("../src/storage/content_inventory_transcript.sql"),
            &[
                "segments_recording_id",
                "segments_recording_run",
                "corrections_segment",
                "candidate_id=?",
            ][..],
        ),
        (
            include_str!("../src/storage/content_inventory_runs.sql"),
            &["runs_recording_id", "runs_recording_status"],
        ),
        (
            include_str!("../src/storage/content_inventory_tracks.sql"),
            &["tracks_recording"],
        ),
        (
            include_str!("../src/storage/content_inventory_derived.sql"),
            &[
                "suggestions_recording",
                "resolutions_suggestion",
                "meeting_notes_revisions_recording",
                "dictations_recording_id",
            ],
        ),
        (
            include_str!("../src/storage/cleanup_count.sql"),
            &["transcript_cleanup_versions_recording"],
        ),
        (
            include_str!("../src/storage/content_inventory_journals.sql"),
            &[
                "owned_audio_removal_plans_recording",
                "owned_audio_removal_live_recording",
                "plan_id=?",
            ],
        ),
    ] {
        let sql = format!("EXPLAIN QUERY PLAN {query}");
        for limit in [CONTENT_INVENTORY_LOOKAHEAD as i64, -1] {
            let plan = sqlx::query_as::<_, (i64, i64, i64, String)>(&sql)
                .bind(A)
                .bind(limit)
                .fetch_all(&library.pool)
                .await
                .unwrap();
            for index in indexes {
                assert!(
                    plan.iter()
                        .any(|row| row.3.contains("SEARCH") && row.3.contains(index)),
                    "{index}: {plan:?}"
                );
            }
            for (_, _, _, detail) in &plan {
                if let Some(name) = detail.strip_prefix("MATERIALIZE ") {
                    assert!(
                        name.ends_with("_totals"),
                        "uncapped row materialization: {plan:?}"
                    );
                }
                assert!(!detail.contains("TEMP B-TREE"), "{plan:?}");
            }
        }
    }
}
