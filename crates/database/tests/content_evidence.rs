use parakeet_application::{
    LibraryWrites,
    dictation::{DictationReceipt, DictationWrites, InsertionReport},
    jobs::OWNERSHIP_PROTOCOL,
    processing::{RunProcessingInput, RunWrites},
    processing_control::CONTROL_PROTOCOL,
    storage::content::{evidence::*, *},
    transcripts::*,
};
use parakeet_database::{SqliteStore, create_empty, migrate, open_existing, open_read_only};
use parakeet_domain::{
    AudioTrack, ImportBundle, ProcessingRun, Recording, TrackKind, TranscriptSegment,
    gestures::InsertionTarget, storage::content::*,
};
use serde_json::json;
use sqlx::SqlitePool;
use std::{path::PathBuf, sync::Arc};

const THEN: &str = "2026-01-01T00:00:00Z";
const FINISHED: &str = "2026-01-01T00:01:00Z";
const NOW: i64 = 1_798_416_000_000;
const PRIVATE_MARKER: &str = "synthetic transcript content outside the evidence projection";

async fn library() -> (tempfile::TempDir, PathBuf, SqlitePool, Arc<SqliteStore>) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("fixture.db");
    create_empty(&path).await.unwrap();
    migrate(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    let store = Arc::new(SqliteStore::new(pool.clone()));
    (directory, path, pool, store)
}

fn bundle(
    id: &str,
    prefix: &str,
    kind: &str,
    mode: Option<&str>,
    sources: &[TrackKind],
) -> ImportBundle {
    ImportBundle {
        recording: Recording {
            id: id.into(),
            source_key: format!("{prefix}:{id}"),
            source_kind: kind.into(),
            source_title: PRIVATE_MARKER.into(),
            title_override: None,
            generated_title: None,
            created_at: THEN.into(),
            duration_ms: Some(1000),
            metadata: json!({"capture_mode":mode}),
        },
        tracks: sources
            .iter()
            .enumerate()
            .map(|(index, kind)| AudioTrack {
                id: format!("{id}-{index}"),
                recording_id: id.into(),
                kind: kind.clone(),
                path: PRIVATE_MARKER.into(),
                start_offset_ms: Some(0),
                sample_rate: Some(16000),
                duration_ms: Some(1000),
                available: true,
                size_bytes: None,
                modified_unix_ms: None,
                provenance: json!({}),
            })
            .collect(),
        segments: Vec::new(),
        original: json!({"transcript":null}),
        warnings: Vec::new(),
    }
}

fn segment(recording: &str, run: &str, track: Option<&str>) -> TranscriptSegment {
    TranscriptSegment {
        id: format!("{run}-text"),
        recording_id: recording.into(),
        run_id: run.into(),
        track_id: track.map(str::to_owned),
        ordinal: 0,
        start_ms: Some(0),
        end_ms: Some(999),
        text: PRIVATE_MARKER.into(),
        speaker_claim: None,
        evidence: json!({}),
    }
}

fn running(id: &str, run_id: &str, track: &str, duration_ms: Option<i64>) -> ProcessingRun {
    let request = RunProcessingInput {
        recording_id: id.into(),
        track_id: track.into(),
        model: "fixture".into(),
        start_ms: 0,
        duration_ms,
        word_timestamps: false,
    };
    ProcessingRun {
        id: run_id.into(),
        recording_id: id.into(),
        kind: "transcription".into(),
        model: "fixture".into(),
        model_revision: "v1".into(),
        status: "running".into(),
        started_at: THEN.into(),
        completed_at: None,
        error: None,
        result: json!({"unrelated":PRIVATE_MARKER}),
        configuration: json!({
            "request": request, "track": {"id":track},
            "ownership_protocol":OWNERSHIP_PROTOCOL, "control_protocol":CONTROL_PROTOCOL,
        }),
    }
}

async fn candidate(
    store: &SqliteStore,
    id: &str,
    revision: i64,
    tracks: Vec<String>,
) -> TranscriptCandidate {
    store
        .create_transcript_candidate(&CreateTranscriptCandidate {
            recording_id: id.into(),
            expected_revision: revision,
            track_ids: tracks,
            model: "fixture".into(),
            model_revision: "v1".into(),
        })
        .await
        .unwrap()
}

async fn complete(
    store: &SqliteStore,
    candidate: &TranscriptCandidate,
    run_id: &str,
    track: &str,
    duration_ms: Option<i64>,
) -> CandidateSettlement {
    let owner = CandidateRunOwner {
        candidate_id: candidate.id.clone(),
        track_id: track.into(),
    };
    let mut run = store
        .start_candidate_run(
            &owner,
            &running(&candidate.recording_id, run_id, track, duration_ms),
            None,
        )
        .await
        .unwrap();
    run.completed_at = Some(FINISHED.into());
    run.status = "completed".into();
    store
        .finish_candidate_run(
            &owner,
            &run,
            &[segment(&candidate.recording_id, run_id, Some(track))],
        )
        .await
        .unwrap()
}

async fn initialize(store: &SqliteStore, bundle: &ImportBundle) -> TranscriptCandidate {
    let id = &bundle.recording.id;
    assert!(store.import(bundle).await.unwrap());
    let tracks = bundle
        .tracks
        .iter()
        .filter(|row| row.kind != TrackKind::Playback)
        .map(|row| row.id.clone())
        .collect::<Vec<_>>();
    let candidate = candidate(store, id, 0, tracks.clone()).await;
    for (index, track) in tracks.iter().enumerate() {
        let settlement =
            complete(store, &candidate, &format!("{id}-run-{index}"), track, None).await;
        if index + 1 == tracks.len() {
            assert!(matches!(
                settlement,
                CandidateSettlement::Initialized { .. }
            ));
        }
    }
    candidate
}

fn hypothetical() -> ContentPolicySelection {
    ContentPolicySelection::Hypothetical {
        policy: ContentRetentionPolicy {
            defaults: ContentRetentionDefaults {
                audio: AudioRetentionRule::AfterSuccessfulOutcome,
                transcript: TranscriptRetentionRule::AfterAge {
                    days: 1.try_into().unwrap(),
                },
            },
            ..Default::default()
        },
    }
}

fn request() -> ContentFactsPageInput {
    ContentFactsPageInput {
        selection: hypothetical(),
        now_ms: NOW,
        limit: 40,
        after: None,
        expected_revision: None,
    }
}

fn row<'a>(page: &'a ContentFactsPage, id: &str) -> &'a EvaluatedContentRecording {
    page.recordings
        .iter()
        .find(|row| row.recording_id == id)
        .unwrap()
}

fn assert_eligible(row: &EvaluatedContentRecording, eligible: bool) {
    assert_eq!(
        row.audio.is_some_and(ContentRetentionDecision::is_eligible),
        eligible,
        "{row:?}"
    );
    assert_eq!(
        row.transcript
            .is_some_and(ContentRetentionDecision::is_eligible),
        eligible,
        "{row:?}"
    );
}

async fn save_delivery(store: &SqliteStore, recording: &str, status: &str, verification: &str) {
    store
        .save_dictation(&DictationReceipt {
            id: format!("delivery-{recording}"),
            recording_id: recording.into(),
            target: InsertionTarget {
                bundle_id: PRIVATE_MARKER.into(),
                process_id: 0,
                element_token: PRIVATE_MARKER.into(),
            },
            raw: PRIVATE_MARKER.into(),
            enhanced: None,
            route: None,
            status: status.into(),
            failure: None,
            created_at: FINISHED.into(),
            insertion: Some(InsertionReport {
                method: "fixture".into(),
                verification: verification.into(),
                clipboard_status: None,
            }),
            timings: Default::default(),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn production_outcomes_and_categories_use_only_scoped_nontext_evidence() {
    let (_dir, path, pool, store) = library().await;
    let meeting = bundle(
        "meeting",
        "parakeet:capture",
        "meeting",
        Some("meeting"),
        &[
            TrackKind::Microphone,
            TrackKind::System,
            TrackKind::Playback,
        ],
    );
    initialize(&store, &meeting).await;
    initialize(
        &store,
        &bundle("youtube", "youtube", "youtube", None, &[TrackKind::File]),
    )
    .await;
    initialize(
        &store,
        &bundle("file", "file", "file", None, &[TrackKind::File]),
    )
    .await;
    initialize(
        &store,
        &bundle(
            "imported-meeting",
            "macparakeet:meeting",
            "meeting",
            None,
            &[TrackKind::System],
        ),
    )
    .await;
    for (id, mode, status, verification) in [
        ("dictation", Some("dictation"), "inserted", "value_readback"),
        ("older-dictation", None, "inserted", "value_readback"),
        (
            "unverified-dictation",
            Some("dictation"),
            "insertion_unverified",
            "paste_dispatched",
        ),
        (
            "failed-dictation",
            Some("dictation"),
            "retained_after_failure",
            "value_readback",
        ),
        (
            "conflicting-category",
            Some("meeting"),
            "inserted",
            "value_readback",
        ),
    ] {
        store
            .import(&bundle(
                id,
                "parakeet:capture",
                "meeting",
                mode,
                &[TrackKind::Microphone],
            ))
            .await
            .unwrap();
        save_delivery(&store, id, status, verification).await;
    }
    initialize(
        &store,
        &bundle(
            "dictation-asr-only",
            "parakeet:capture",
            "meeting",
            Some("dictation"),
            &[TrackKind::Microphone],
        ),
    )
    .await;
    let mut unknown = bundle(
        "unknown-native",
        "parakeet:capture",
        "meeting",
        None,
        &[TrackKind::Microphone],
    );
    unknown.recording.source_title = "Dictation 2026-01-01T00:00:00Z".into();
    store.import(&unknown).await.unwrap();
    let mut legacy = bundle(
        "legacy",
        "macparakeet:file",
        "file",
        None,
        &[TrackKind::File],
    );
    legacy.recording.created_at = "unknown".into();
    legacy
        .segments
        .push(segment("legacy", "import:legacy", None));
    store.import(&legacy).await.unwrap();
    let mut partial_capture = meeting.clone();
    partial_capture.recording.id = "partial-native".into();
    partial_capture.recording.source_key = "parakeet:capture:partial-native".into();
    partial_capture.recording.metadata["capture"]["stop_reason"] = json!("low_disk");
    partial_capture.tracks.clear();
    store.import(&partial_capture).await.unwrap();
    store
        .import(&bundle(
            "youtube-unprocessed",
            "youtube",
            "youtube",
            None,
            &[TrackKind::File],
        ))
        .await
        .unwrap();
    let mut missing_source = bundle(
        "capture-missing-source",
        "parakeet:capture",
        "meeting",
        Some("meeting"),
        &[TrackKind::Microphone],
    );
    missing_source.recording.metadata["capture"]["requestedSystemAudio"] = json!(true);
    initialize(&store, &missing_source).await;
    let mut malformed = bundle("bad-time", "file", "file", None, &[TrackKind::File]);
    malformed.recording.created_at = "unparseable".into();
    initialize(&store, &malformed).await;

    let mut failed_plan = bundle(
        "failed-plan",
        "parakeet:capture",
        "meeting",
        Some("meeting"),
        &[TrackKind::Microphone],
    );
    failed_plan.recording.metadata["meeting_finalization"] =
        json!({"status":"failed","failures":[{"message":PRIVATE_MARKER}]});
    store.import(&failed_plan).await.unwrap();
    store
        .import(&bundle(
            "too-many-sources",
            "file",
            "file",
            None,
            &vec![TrackKind::File; MAX_SOURCE_EVIDENCE + 1],
        ))
        .await
        .unwrap();
    let mut missing_date = bundle("missing-date", "file", "file", None, &[TrackKind::File]);
    missing_date.recording.created_at = "unknown".into();
    initialize(&store, &missing_date).await;

    let readonly = open_read_only(&path).await.unwrap();
    let service = ContentFactsService::new(Arc::new(SqliteStore::new(readonly.clone())));
    let initial = service
        .page(ContentFactsPageInput {
            selection: ContentPolicySelection::Saved,
            ..request()
        })
        .await
        .unwrap();
    assert!(
        initial
            .recordings
            .iter()
            .all(|row| !row.audio.is_some_and(ContentRetentionDecision::is_eligible))
    );
    let page = service.page(request()).await.unwrap();
    assert_eq!(initial.revision, page.revision);
    for (id, category) in [
        ("meeting", RetentionRecordingCategory::NativeMeeting),
        (
            "imported-meeting",
            RetentionRecordingCategory::ImportedMeeting,
        ),
        ("file", RetentionRecordingCategory::File),
        ("youtube", RetentionRecordingCategory::YouTube),
    ] {
        let output = row(&page, id);
        assert_eq!(output.category, category);
        assert!(matches!(
            output.work,
            ContentWorkEvidence::VerifiedTranscription { .. }
        ));
        assert_eligible(output, true);
    }
    for id in ["dictation", "older-dictation"] {
        let output = row(&page, id);
        assert_eq!(output.category, RetentionRecordingCategory::Dictation);
        assert_eq!(
            output.work,
            ContentWorkEvidence::ConfirmedDelivery {
                receipt_id: format!("delivery-{id}")
            }
        );
        assert_eligible(output, true);
    }
    for (id, work) in [
        (
            "unverified-dictation",
            ContentWorkEvidence::UnverifiedDelivery,
        ),
        ("failed-dictation", ContentWorkEvidence::FailedDelivery),
        (
            "conflicting-category",
            ContentWorkEvidence::ContradictoryCategory,
        ),
        ("dictation-asr-only", ContentWorkEvidence::MissingDelivery),
        ("unknown-native", ContentWorkEvidence::UnknownCategory),
        (
            "capture-missing-source",
            ContentWorkEvidence::IncompleteCapture,
        ),
        ("failed-plan", ContentWorkEvidence::FailedWork),
        ("too-many-sources", ContentWorkEvidence::EvidenceLimit),
        ("partial-native", ContentWorkEvidence::IncompleteCapture),
        ("youtube-unprocessed", ContentWorkEvidence::MissingCurrent),
        ("legacy", ContentWorkEvidence::UnverifiedLegacyCurrent),
    ] {
        assert_eq!(row(&page, id).work, work);
        assert_eligible(row(&page, id), false);
    }
    assert_eq!(
        row(&page, "legacy").recorded_at,
        RetentionRecordingTime::Missing
    );
    assert_eq!(
        row(&page, "bad-time").recorded_at,
        RetentionRecordingTime::Invalid
    );
    let missing_date = row(&page, "missing-date");
    assert!(missing_date.audio.unwrap().is_eligible());
    assert_eq!(
        missing_date.transcript.unwrap().reason,
        ContentRetentionReason::MissingOrInvalidRecordingTime
    );
    assert_eligible(row(&page, "bad-time"), false);
    assert!(
        !serde_json::to_string(&page)
            .unwrap()
            .contains(PRIVATE_MARKER)
    );
    assert_eq!(
        service.page(request()).await.unwrap().revision,
        page.revision
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT evidence_revision FROM content_retention_policy")
            .fetch_one(&pool)
            .await
            .unwrap() as u64,
        page.revision.evidence
    );
}

#[tokio::test]
async fn current_proof_follows_accept_restore_sources_and_recoverable_work() {
    let (_dir, _path, pool, store) = library().await;
    let mut imported = bundle(
        "mixed",
        "macparakeet:meeting",
        "meeting",
        None,
        &[TrackKind::Microphone, TrackKind::System],
    );
    imported
        .segments
        .push(segment("mixed", "import:mixed", None));
    store.import(&imported).await.unwrap();
    let service = ContentFactsService::new(store.clone());
    let initial = service.page(request()).await.unwrap();
    let initial_revision = row(&initial, "mixed").current_revision.unwrap();

    let partial = candidate(&store, "mixed", initial_revision, vec!["mixed-0".into()]).await;
    assert_eq!(
        row(&service.page(request()).await.unwrap(), "mixed").work,
        ContentWorkEvidence::PendingPreview
    );
    assert_eq!(
        complete(&store, &partial, "bounded", "mixed-0", Some(500)).await,
        CandidateSettlement::Staged(CandidateState::Ineligible)
    );
    store
        .decide_candidate(&DecideCandidateInput {
            recording_id: "mixed".into(),
            candidate_id: partial.id,
            expected_revision: initial_revision,
            decision: CandidateDecision::Discard,
        })
        .await
        .unwrap();
    assert_eq!(
        row(&service.page(request()).await.unwrap(), "mixed").work,
        ContentWorkEvidence::UnverifiedLegacyCurrent
    );
    let ready = candidate(
        &store,
        "mixed",
        initial_revision,
        vec!["mixed-0".into(), "mixed-1".into()],
    )
    .await;
    complete(&store, &ready, "accepted-mic", "mixed-0", None).await;
    complete(&store, &ready, "accepted-system", "mixed-1", None).await;
    assert_eq!(
        row(&service.page(request()).await.unwrap(), "mixed").work,
        ContentWorkEvidence::PendingPreview
    );
    let accepted = store
        .decide_candidate(&DecideCandidateInput {
            recording_id: "mixed".into(),
            candidate_id: ready.id.clone(),
            expected_revision: initial_revision,
            decision: CandidateDecision::Accept,
        })
        .await
        .unwrap();
    let accepted_page = service.page(request()).await.unwrap();
    assert_eq!(
        row(&accepted_page, "mixed").work,
        ContentWorkEvidence::VerifiedTranscription {
            candidate_id: ready.id,
            run_ids: vec!["accepted-mic".into(), "accepted-system".into()],
        }
    );
    assert_eligible(row(&accepted_page, "mixed"), true);
    let mut active = running("mixed", "other-work", "mixed-0", None);
    active.kind = "diarization".into();
    store.start(&active).await.unwrap();
    assert_eq!(
        row(&service.page(request()).await.unwrap(), "mixed").work,
        ContentWorkEvidence::ActiveWork
    );
    for (status, expected) in [
        ("failed", ContentWorkEvidence::FailedWork),
        ("interrupted", ContentWorkEvidence::RecoverableWork),
    ] {
        sqlx::query("UPDATE runs SET status = ?1 WHERE id = 'other-work'")
            .bind(status)
            .execute(&pool)
            .await
            .unwrap();
        let page = service.page(request()).await.unwrap();
        assert_eq!(row(&page, "mixed").work, expected);
        assert_eligible(row(&page, "mixed"), false);
    }
    sqlx::query("DELETE FROM runs WHERE id = 'other-work'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO tracks (id, recording_id, data) VALUES ('extra-source', 'mixed', '{\"kind\":\"system\"}')")
        .execute(&pool).await.unwrap();
    assert_eq!(
        row(&service.page(request()).await.unwrap(), "mixed").work,
        ContentWorkEvidence::IncompleteCurrentCoverage
    );
    sqlx::query("DELETE FROM tracks WHERE id = 'extra-source'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE transcript_candidate_decisions SET run_ids = '[\"accepted-mic\"]' WHERE recording_id = 'mixed' AND decision = 'accept'")
        .execute(&pool).await.unwrap();
    assert_eq!(
        row(&service.page(request()).await.unwrap(), "mixed").work,
        ContentWorkEvidence::ContradictoryCurrent
    );
    store
        .restore_original(&RestoreOriginalInput {
            recording_id: "mixed".into(),
            expected_revision: accepted.resulting_revision,
        })
        .await
        .unwrap();
    assert_eq!(
        row(&service.page(request()).await.unwrap(), "mixed").work,
        ContentWorkEvidence::UnverifiedLegacyCurrent
    );
}

#[tokio::test]
async fn keyset_cursor_binds_clock_policy_protection_and_evidence() {
    let (_dir, path, _pool, store) = library().await;
    for index in 0..45 {
        let id = format!("key-{index:03}");
        store
            .import(&bundle(&id, "file", "file", None, &[TrackKind::File]))
            .await
            .unwrap();
    }
    let second_pool = open_existing(&path).await.unwrap();
    let second_store = Arc::new(SqliteStore::new(second_pool.clone()));
    let settings = ContentRetentionService::new(second_store.clone(), second_store.clone());
    let service = ContentFactsService::new(store.clone());
    let first = service.page(request()).await.unwrap();
    assert_eq!(first.recordings.len(), 40);
    assert_eq!(first.recordings[0].recording_id, "key-000");
    assert_eq!(first.recordings[39].recording_id, "key-039");
    let cursor = first.next.unwrap();
    let continuation = |cursor| ContentFactsPageInput {
        after: Some(cursor),
        ..request()
    };
    let tail = service.page(continuation(cursor.clone())).await.unwrap();
    assert_eq!(tail.recordings.len(), 5);
    assert_eq!(tail.recordings[0].recording_id, "key-040");
    assert_eq!(tail.recordings[4].recording_id, "key-044");
    assert!(tail.next.is_none());
    assert_eq!(tail.revision, first.revision);
    let wrong_clock = ContentFactsPageInput {
        now_ms: NOW + 1,
        ..continuation(cursor.clone())
    };
    let wrong_policy = ContentFactsPageInput {
        selection: ContentPolicySelection::Saved,
        ..continuation(cursor.clone())
    };
    for input in [
        wrong_clock,
        wrong_policy,
        ContentFactsPageInput {
            limit: 41,
            ..request()
        },
    ] {
        assert!(matches!(
            service.page(input).await,
            Err(ReadContentFactsError::Invalid(_))
        ));
    }

    settings
        .set_protection(SetContentProtectionInput {
            recording_id: "key-040".into(),
            keep_indefinitely: true,
            expected_revision: first.revision.policy,
        })
        .await
        .unwrap();
    assert!(matches!(service.page(continuation(cursor)).await,
        Err(ReadContentFactsError::Stale { expected, actual }) if actual.policy == expected.policy + 1 && actual.evidence == expected.evidence));

    let page = service.page(request()).await.unwrap();
    let pending = candidate(&second_store, "key-040", 0, vec!["key-040-0".into()]).await;
    assert!(
        matches!(service.page(continuation(page.next.unwrap())).await,
        Err(ReadContentFactsError::Stale { expected, actual }) if actual.policy == expected.policy && actual.evidence > expected.evidence)
    );
    let refreshed = service.page(request()).await.unwrap();
    let tail = service
        .page(continuation(refreshed.next.unwrap()))
        .await
        .unwrap();
    let protected = row(&tail, "key-040");
    assert_eq!(
        protected.pending_preview_id.as_deref(),
        Some(pending.id.as_str())
    );
    assert!(protected.protected);
    assert_eq!(protected.work, ContentWorkEvidence::PendingPreview);
    assert_eq!(
        protected.audio.unwrap().reason,
        ContentRetentionReason::RecordingProtected
    );

    // A read already in progress keeps its settings and work snapshot even
    // while a second pool commits a removal of the candidate.
    let mut reader = second_pool.begin().await.unwrap();
    let epoch =
        sqlx::query_scalar::<_, i64>("SELECT evidence_revision FROM content_retention_policy")
            .fetch_one(&mut *reader)
            .await
            .unwrap();
    store
        .decide_candidate(&DecideCandidateInput {
            recording_id: "key-040".into(),
            candidate_id: pending.id,
            expected_revision: 0,
            decision: CandidateDecision::Discard,
        })
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT evidence_revision FROM content_retention_policy")
            .fetch_one(&mut *reader)
            .await
            .unwrap(),
        epoch
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM transcript_candidates WHERE recording_id = 'key-040'"
        )
        .fetch_one(&mut *reader)
        .await
        .unwrap(),
        1
    );
    reader.rollback().await.unwrap();
    assert!(matches!(
        service
            .page(ContentFactsPageInput {
                expected_revision: Some(tail.revision),
                ..request()
            })
            .await,
        Err(ReadContentFactsError::Stale { .. })
    ));
}

#[tokio::test]
async fn query_plans_scope_work_to_indexed_recording_keys() {
    let (_dir, _path, pool, _store) = library().await;
    use sqlx::Row;
    let mut plans = Vec::new();
    for (file, text, index) in [
        (
            "page",
            include_str!("../src/storage/content_evidence_recordings.sql"),
            "sqlite_autoindex_recordings_1",
        ),
        (
            "sources",
            include_str!("../src/storage/content_evidence_sources.sql"),
            "tracks_recording",
        ),
        (
            "current",
            include_str!("../src/storage/content_evidence_current.sql"),
            "segments_recording_run",
        ),
        (
            "delivery",
            include_str!("../src/storage/content_evidence_delivery.sql"),
            "dictations_recording_id",
        ),
        (
            "unsettled",
            include_str!("../src/storage/content_evidence_unsettled.sql"),
            "runs_recording_status",
        ),
    ] {
        let statement = format!("EXPLAIN QUERY PLAN {text}");
        let query = sqlx::query(&statement).bind("fixture");
        let query = match file {
            "page" => query.bind("fixture").bind(41).bind(None::<String>),
            "delivery" => query,
            _ => query.bind(17),
        };
        let plan = query
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<String, _>("detail"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            plan.lines()
                .any(|line| line.contains("SEARCH") && line.contains(index)),
            "{file}: {plan}"
        );
        assert!(
            !plan.lines().any(|line| matches!(
                line,
                "SCAN recordings"
                    | "SCAN tracks"
                    | "SCAN segments"
                    | "SCAN runs"
                    | "SCAN dictations"
            )),
            "{file}: {plan}"
        );
        plans.push((file, plan));
    }
    for (file, plan) in plans {
        println!("{file}:\n{plan}");
    }
}

#[tokio::test]
async fn explicit_index_and_generation_migration_preserves_populated_schema_14() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.db");
    create_empty(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    let old = sqlx::migrate!("./migrations");
    sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            old.iter().filter(|m| m.version <= 14).cloned().collect(),
        ),
        ..sqlx::migrate::Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    let store = Arc::new(SqliteStore::new(pool.clone()));
    initialize(
        &store,
        &bundle("existing", "youtube", "youtube", None, &[TrackKind::File]),
    )
    .await;
    let settings = ContentRetentionService::new(store.clone(), store.clone());
    let ContentPolicySelection::Hypothetical { policy } = hypothetical() else {
        unreachable!()
    };
    settings
        .save_policy(SaveContentRetentionPolicyInput {
            policy,
            expected_revision: 0,
        })
        .await
        .unwrap();
    settings
        .set_protection(SetContentProtectionInput {
            recording_id: "existing".into(),
            keep_indefinitely: true,
            expected_revision: 1,
        })
        .await
        .unwrap();
    assert!(
        ContentFactsService::new(store.clone())
            .page(request())
            .await
            .is_err()
    );
    assert_eq!(
        parakeet_database::verify(&path).await.unwrap()["schema_version"],
        14
    );
    pool.close().await;

    migrate(&path).await.unwrap();
    let read = open_read_only(&path).await.unwrap();
    let service = ContentFactsService::new(Arc::new(SqliteStore::new(read)));
    let page = service
        .page(ContentFactsPageInput {
            selection: ContentPolicySelection::Saved,
            ..request()
        })
        .await
        .unwrap();
    assert_eq!(
        page.revision,
        ContentFactsRevision {
            policy: 2,
            evidence: 0
        }
    );
    assert!(matches!(
        row(&page, "existing").work,
        ContentWorkEvidence::VerifiedTranscription { .. }
    ));
    assert_eq!(
        row(&page, "existing").audio.unwrap().reason,
        ContentRetentionReason::RecordingProtected
    );
    assert_eq!(
        parakeet_database::verify(&path).await.unwrap()["schema_version"],
        28
    );
}
