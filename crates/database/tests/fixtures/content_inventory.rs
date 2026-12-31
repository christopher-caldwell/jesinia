use super::*;
use jesinia_application::{
    storage::content::inventory::*,
    transcripts::{CandidateDecision, DecideCandidateInput, TranscriptDecisionService},
};

async fn readonly_inventory(library: &Library) -> ContentInventoryService {
    ContentInventoryService::new(Arc::new(SqliteStore::new(
        open_read_only(&library.database).await.unwrap(),
    )))
}

async fn run_preview(library: &Library, seed: &Seed, marker: &str) -> (String, i64) {
    run_preview_with_model(library, seed, marker, "inventory-fixture").await
}

pub(super) async fn run_preview_with_model(
    library: &Library,
    seed: &Seed,
    marker: &str,
    model: &str,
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
            model: model.into(),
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
        model: model.into(),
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
                model: model.into(),
                model_revision: "1".into(),
                started_at: THEN.into(),
                completed_at: None,
                error: None,
                result: json!(null),
                configuration: json!({"request":request,"track":{"id":seed.track,"recording_id":seed.id},
            "ownership_protocol":OWNERSHIP_PROTOCOL,"control_protocol":CONTROL_PROTOCOL}),
            },
            None,
        )
        .await
        .unwrap();
    run.status = "completed".into();
    run.completed_at = Some(THEN.into());
    run.result = json!({"raw":[{"text":marker}],"intervals":[]});
    library
        .store
        .finish_candidate_run(
            &owner,
            &run,
            &[TranscriptSegment {
                id: format!("{run_id}-0"),
                run_id,
                recording_id: seed.id.clone(),
                track_id: Some(seed.track.clone()),
                ordinal: 0,
                start_ms: Some(0),
                end_ms: Some(999),
                text: marker.into(),
                speaker_claim: None,
                evidence: json!({}),
            }],
        )
        .await
        .unwrap();
    (candidate.id, revision)
}

#[tokio::test]
async fn scoped_inventory_counts_replaced_and_derived_content_without_projecting_markers() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &["original needle"]).await;
    let other = library.seed(B, None, &["unrelated needle"]).await;
    library.profile().await;
    for (id, action, text) in [
        ("c1", "assign", None),
        ("c2", "unknown", None),
        ("c3", "text", Some("correction needle")),
        ("c4", "undo", None),
    ] {
        library
            .store
            .correct(
                &Correction {
                    id: id.into(),
                    segment_id: format!("{}-0", seed.run),
                    profile_id: (action == "assign").then(|| "fixture-profile".to_string()),
                    replacement_text: text.map(str::to_owned),
                    action: action.into(),
                    created_at: THEN.into(),
                    batch: None,
                },
                match id {
                    "c1" => 0,
                    "c2" => 1,
                    "c3" => 2,
                    _ => 3,
                },
                None,
            )
            .await
            .unwrap();
    }
    let (accepted, revision) = run_preview(&library, &seed, "accepted needle").await;
    TranscriptDecisionService::new(library.store.clone(), library.store.clone())
        .decide_candidate(DecideCandidateInput {
            recording_id: seed.id.clone(),
            candidate_id: accepted,
            expected_revision: revision,
            decision: CandidateDecision::Accept,
        })
        .await
        .unwrap();
    run_preview(&library, &seed, "pending needle").await;
    library.enroll(&seed).await;
    sqlx::query("UPDATE recordings SET title_override = 'user needle', generated_title = 'generated needle',
        metadata = json_set(metadata, '$.meeting_analysis', json(?2), '$.analysis_history', json(?3))
        WHERE id = ?1").bind(&seed.id).bind(r#"{"status":"failed","data":"analysis needle"}"#)
        .bind(r#"[{"snapshot":"historical needle"}]"#).execute(&library.pool).await.unwrap();
    for (id, label) in [(&seed.id, "selected"), (&other.id, "unrelated")] {
        sqlx::query("INSERT INTO meeting_notes_revisions(id,recording_id,data) VALUES (?1,?2,?3)")
            .bind(format!("{label}-note"))
            .bind(id)
            .bind(json!({"notes":"notes needle","template":{"id":"shared needle"}}).to_string())
            .execute(&library.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO dictations(id,recording_id,data) VALUES (?1,?2,?3)")
            .bind(format!("{label}-receipt"))
            .bind(id)
            .bind(r#"{"raw":"raw needle","enhanced":"enhanced needle"}"#)
            .execute(&library.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO speaker_suggestions(id,recording_id,data) VALUES (?1,?2,?3)")
            .bind(format!("{label}-suggestion"))
            .bind(id)
            .bind(r#"{"decision":"speaker needle"}"#)
            .execute(&library.pool)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO suggestion_resolutions(id,suggestion_id,profile_id,data) VALUES ('resolved','selected-suggestion','fixture-profile',?1)")
        .bind(r#"{"action":"undo","marker":"resolution needle"}"#).execute(&library.pool).await.unwrap();
    sqlx::query("INSERT INTO meeting_assistance_automatic(recording_id,finalization_id,kind,started_at) VALUES (?1,'workflow needle','notes',?2)")
        .bind(&seed.id).bind(THEN).execute(&library.pool).await.unwrap();
    let snapshot = readonly_inventory(&library).await;
    let before = library
        .store
        .current_content_audio_revision()
        .await
        .unwrap();
    let result = snapshot
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    assert_eq!(result.snapshot.observed_revision, before);
    assert!(!serde_json::to_string(&result).unwrap().contains("needle"));
    assert_eq!(
        result.snapshot.recording.source,
        InventorySource::NativeCapture
    );
    assert!(result.snapshot.recording.user_title && result.snapshot.recording.generated_title);
    assert!(
        result.snapshot.recording.analysis_checkpoint && result.snapshot.recording.analysis_history
    );
    assert_eq!(result.snapshot.transcript.segments, 3);
    assert_eq!(result.snapshot.transcript.segments_outside_current, 2);
    assert_eq!(result.snapshot.transcript.original_projected_segments, 1);
    assert_eq!(result.snapshot.transcript.current_projected_segments, 1);
    assert!(result.snapshot.transcript.candidate_reserved);
    assert_eq!(result.snapshot.transcript.candidate_attempt_slots, 1);
    assert_eq!(result.snapshot.transcript.accepted_decisions, 1);
    assert_eq!(result.snapshot.transcript.corrections, 4);
    assert_eq!(result.snapshot.transcript.manual_unknown_rows, 1);
    assert_eq!(result.snapshot.transcript.undo_rows, 1);
    assert_eq!(result.snapshot.runs.raw_result_envelopes, 2);
    assert_eq!(result.snapshot.derived.note_revisions, 1);
    assert_eq!(result.snapshot.derived.dictation_receipts, 1);
    assert_eq!(result.snapshot.derived.dictation_raw_copies, 1);
    assert_eq!(result.snapshot.derived.dictation_enhanced_copies, 1);
    assert_eq!(result.snapshot.derived.speaker_suggestions, 1);
    assert_eq!(result.snapshot.derived.profile_linked_resolutions, 1);
    assert!(result.snapshot.derived.notes_template_reference);
    assert!(
        result
            .dependencies
            .contains(&InventoryDependency::LinkedEnrollment)
    );
    assert!(
        result
            .dependencies
            .contains(&InventoryDependency::PendingTranscriptDecision)
    );
    assert!(
        result
            .dependencies
            .contains(&InventoryDependency::UnfinishedAssistance)
    );
    assert!(
        result
            .dependencies
            .contains(&InventoryDependency::UnfinishedWorkflow)
    );
    assert!(
        result
            .preserve_shared
            .contains(&SharedContentToPreserve::SpeakerProfilesAndUnrelatedExamples)
    );

    let unrelated = snapshot
        .inspect(&other.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(unrelated.snapshot.derived.suggestion_resolutions, 0);
    assert_eq!(unrelated.snapshot.transcript.corrections, 0);
    assert_eq!(unrelated.snapshot.transcript.segments, 1);
    assert!(!unrelated.snapshot.linked_enrollment);
    assert_eq!(
        library
            .store
            .current_content_audio_revision()
            .await
            .unwrap(),
        before
    );
    assert!(matches!(
        snapshot
            .inspect("unknown", ContentInventoryScope::WholeRecording)
            .await,
        Err(InspectContentInventoryError::NotFound)
    ));
}

#[tokio::test]
async fn legacy_snapshot_and_bounded_members_remain_distinct_from_external_inspection() {
    let library = Library::new().await;
    let id = "legacy-fixture";
    let segments = (0..140)
        .map(|ordinal| TranscriptSegment {
            id: format!("segment-{ordinal:03}"),
            recording_id: id.into(),
            run_id: format!("import:{id}"),
            track_id: None,
            ordinal,
            start_ms: None,
            end_ms: None,
            text: "legacy import needle".into(),
            speaker_claim: None,
            evidence: json!({}),
        })
        .collect();
    library.store.import(&ImportBundle {
        recording: Recording {
            id: id.into(), source_key: "macparakeet:meeting:fixture".into(), source_kind: "meeting".into(),
            source_title: "legacy name needle".into(), title_override: None, generated_title: None,
            created_at: THEN.into(), duration_ms: None,
            metadata: json!({"origin":"macparakeet_database_read_only", "source_url":"private needle"}),
        },
        tracks: vec![AudioTrack {
            id: "external-track".into(), recording_id: id.into(), kind: TrackKind::File,
            path: library.root.join("unopened-source-needle.caf").to_str().unwrap().into(),
            start_offset_ms: None, sample_rate: None, duration_ms: None, available: false,
            size_bytes: None, modified_unix_ms: None,
            provenance: json!({"ownership":"external_read_only"}),
        }],
        segments, original: json!({"rawTranscript":"embedded needle"}), warnings: vec![],
    }).await.unwrap();
    // A correction after the segment cap must leave coverage incomplete,
    // even when the bounded correction result is zero.
    library
        .store
        .correct(
            &Correction {
                id: "beyond-cap".into(),
                segment_id: "segment-139".into(),
                profile_id: None,
                replacement_text: Some("beyond cap needle".into()),
                action: "text".into(),
                created_at: THEN.into(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    library.profile().await;
    sqlx::query("INSERT INTO voice_examples(id,profile_id,data) VALUES ('legacy-unresolved','fixture-profile','{}')")
        .execute(&library.pool).await.unwrap();
    ContentRetentionService::new(library.store.clone(), library.store.clone())
        .set_protection(SetContentProtectionInput {
            recording_id: id.into(),
            keep_indefinitely: true,
            expected_revision: 0,
        })
        .await
        .unwrap();
    let view = readonly_inventory(&library)
        .await
        .inspect(id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(
        view.snapshot.recording.source,
        InventorySource::LegacyCatalog
    );
    assert!(
        view.snapshot.recording.original_snapshot
            && view.snapshot.recording.recognized_transcript_envelope
    );
    assert_eq!(
        view.snapshot.transcript.imported_segments,
        CONTENT_INVENTORY_LOOKAHEAD
    );
    assert_eq!(
        view.snapshot.transcript.current_projected_segments,
        CONTENT_INVENTORY_LOOKAHEAD
    );
    assert_eq!(view.snapshot.transcript.corrections, 0);
    assert!(
        view.dependencies
            .contains(&InventoryDependency::BoundedDatabaseCoverage)
    );
    assert!(
        view.dependencies
            .contains(&InventoryDependency::RecordingProtection)
    );
    assert!(
        view.dependencies
            .contains(&InventoryDependency::UnresolvedEnrollment)
    );
    assert!(!view.snapshot.linked_enrollment);
    assert_eq!(view.snapshot.tracks.external_locators, 1);
    assert_eq!(view.snapshot.tracks.available_locators, 0);
    assert!(
        view.unresolved
            .contains(&UninspectedContentEvidence::ExternalLocatorsAndFileAliases)
    );
    assert!(
        view.unresolved
            .contains(&UninspectedContentEvidence::SourceAndImportCopies)
    );
    assert!(
        view.preserve_shared
            .contains(&SharedContentToPreserve::ExternalOriginals)
    );
    assert!(!serde_json::to_string(&view).unwrap().contains("needle"));
}

#[tokio::test]
async fn terminal_and_live_journal_rows_have_distinct_scope_dependencies() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    for (id, recording, track, restored, settled, released) in [
        ("restored", &seed.id, &seed.track, Some(30_i64), None, None),
        (
            "released",
            &seed.id,
            &seed.track,
            None,
            Some(20_i64),
            Some(30_i64),
        ),
        ("live", &seed.id, &seed.track, None, None, None),
        (
            "other-live",
            &other.id,
            &other.track,
            None,
            Some(20_i64),
            None,
        ),
    ] {
        let evidence =
            json!({"tracks":[{"track_id":track,"private":"journal needle"}]}).to_string();
        sqlx::query("INSERT INTO owned_audio_removal_plans(id,recording_id,evidence,digest) VALUES (?1,?2,?3,?4)")
            .bind(id).bind(recording).bind(&evidence).bind("0".repeat(64)).execute(&library.pool).await.unwrap();
        sqlx::query("INSERT INTO owned_audio_removal_intents
            (plan_id,recording_id,reviewed_digest,evidence,intended_at_ms,restoring_at_ms,restored_at_ms,settled_at_ms)
            VALUES (?1,?2,?3,?4,10,?5,?6,?7)")
            .bind(id).bind(recording).bind("0".repeat(64)).bind(&evidence)
            .bind(restored.map(|_: i64| 12_i64)).bind(restored).bind(settled)
            .execute(&library.pool).await.unwrap();
        if settled.is_some() {
            sqlx::query(
                "UPDATE owned_audio_recovery_entries SET state='staged' WHERE plan_id = ?1",
            )
            .bind(id)
            .execute(&library.pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO owned_audio_payload_releases
                (plan_id,ordinal,original_parent,staging_parent,intended_at_ms,outcome,completed_at_ms)
                VALUES (?1,0,'{}','{}',20,?2,?3)")
                .bind(id).bind(released.map(|_| "verified_unlink")).bind(released)
                .execute(&library.pool).await.unwrap();
        }
        if let Some(time) = released {
            sqlx::query(
                "UPDATE owned_audio_removal_intents SET released_at_ms = ?2 WHERE plan_id = ?1",
            )
            .bind(id)
            .bind(time)
            .execute(&library.pool)
            .await
            .unwrap();
        }
    }
    sqlx::query(
        "UPDATE tracks SET data = json_set(data, '$.path', '', '$.available', json('false'),
            '$.size_bytes', NULL, '$.modified_unix_ms', NULL,
            '$.provenance.intentional_removal_plan_id', 'released') WHERE id = ?1",
    )
    .bind(&seed.track)
    .execute(&library.pool)
    .await
    .unwrap();
    let inventory = readonly_inventory(&library).await;
    let whole = inventory
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(whole.snapshot.tracks.removed_locators, 1);
    assert_eq!(whole.snapshot.audio_journals.reviewed_plans, 3);
    assert_eq!(whole.snapshot.audio_journals.intents, 3);
    assert!(whole.snapshot.audio_journals.live_intent);
    assert!(!whole.snapshot.audio_journals.live_settled_intent);
    assert_eq!(whole.snapshot.audio_journals.restored_intents, 1);
    assert_eq!(whole.snapshot.audio_journals.released_intents, 1);
    assert_eq!(whole.snapshot.audio_journals.pending_release_rows, 0);
    assert_eq!(whole.snapshot.audio_journals.verified_unlinks, 1);
    assert!(
        whole
            .dependencies
            .contains(&InventoryDependency::TerminalJournalRetirement)
    );
    assert!(!serde_json::to_string(&whole).unwrap().contains("needle"));
    let transcript = inventory
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    assert_eq!(whole.snapshot, transcript.snapshot);
    assert!(
        transcript
            .dependencies
            .contains(&InventoryDependency::LiveAudioJournal)
    );
    assert!(
        !transcript
            .dependencies
            .contains(&InventoryDependency::TerminalJournalRetirement)
    );
    let unrelated = inventory
        .inspect(&other.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(unrelated.snapshot.audio_journals.intents, 1);
    assert_eq!(unrelated.snapshot.audio_journals.pending_release_rows, 1);
    assert!(unrelated.snapshot.audio_journals.live_settled_intent);
}
