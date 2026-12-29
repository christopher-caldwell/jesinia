use super::{
    locked_audio_review::review,
    recovery_artifact_inventory::{review_id, save_cleanup, scratch},
    *,
};
use parakeet_application::{
    cleanup::CleanupState,
    storage::content::{
        exact_review::*,
        inventory::{ContentInventoryScope, ContentInventoryService, InventoryDependency},
        removal::{
            AudioRemovalJournalStore, AudioRemovalRevalidationStore, AudioRestorationService,
        },
    },
};

async fn service(library: &Library) -> ExactContentReviewService {
    ExactContentReviewService::new(Arc::new(SqliteStore::new(
        open_read_only(&library.database).await.unwrap(),
    )))
}

async fn change(pool: &SqlitePool, sql: &str, key: &str) {
    assert_eq!(
        sqlx::query(sql)
            .bind(key)
            .execute(pool)
            .await
            .unwrap()
            .rows_affected(),
        1
    );
}

#[tokio::test]
async fn long_review_hashes_same_count_late_history_beyond_quick_inventory() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let mut tx = library.pool.begin().await.unwrap();
    let run = "historical-failure";
    sqlx::query("INSERT INTO runs(id,recording_id,kind,status,data) VALUES(?1,?2,'transcription','failed',json_object('result',json_object('raw','private-old-run')))")
        .bind(run).bind(&seed.id).execute(&mut *tx).await.unwrap();
    sqlx::query("WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<1700)
        INSERT INTO segments(id,recording_id,run_id,start_ms,ordinal,data)
        SELECT printf('history-%04d',n),?1,?2,0,n,json_object('text','private-old-segment','track_id',?3) FROM ids")
        .bind(&seed.id).bind(run).bind(&seed.track).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO corrections(id,segment_id,data) VALUES
        ('late-edit','history-1700',json_object('action','text','replacement_text','private-correction'))")
        .execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO meeting_notes_revisions(id,recording_id,data)
        VALUES ('review-note',?1,json_object('notes','private-old-note'))",
    )
    .bind(&seed.id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("UPDATE recordings SET title_override='private-user-title',generated_title='private-generated-title',
        original=json_object('transcript','private-imported-copy') WHERE id=?1")
        .bind(&seed.id).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();

    let exact = service(&library).await;
    let scope = ContentInventoryScope::TranscriptOnly;
    let start = std::time::Instant::now();
    let mut previous = exact.inspect(&seed.id, scope).await.unwrap();
    eprintln!(
        "exact database review 1,702-segment fixture: {} ms",
        start.elapsed().as_millis()
    );
    assert_eq!(previous.inventory.snapshot.transcript.segments, 1702);
    assert_eq!(previous.inventory.snapshot.count_lookahead, None);
    assert_eq!(previous.inventory.snapshot.transcript.corrections, 1);
    assert_eq!(previous.inventory.snapshot.derived.note_revisions, 1);
    let quick = ContentInventoryService::new(library.store.clone())
        .inspect(&seed.id, scope)
        .await
        .unwrap();
    assert_eq!(quick.snapshot.transcript.segments, 129);
    assert_eq!(previous, exact.inspect(&seed.id, scope).await.unwrap());
    assert_eq!(previous.treatment.user_title, ContentTreatment::Preserve);
    assert_eq!(
        previous.treatment.generated_title,
        ContentTreatment::ReviewForRemoval
    );
    assert_eq!(
        previous.treatment.source_locators,
        ContentTreatment::Preserve
    );
    assert_eq!(
        previous.treatment.source_envelopes,
        ContentTreatment::SplitMixedEnvelope
    );
    let whole = exact
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_ne!(whole.stamp, previous.stamp);
    assert_eq!(
        whole.treatment.user_title,
        ContentTreatment::ReviewForRemoval
    );
    assert_eq!(
        whole.treatment.source_locators,
        ContentTreatment::ReviewForRemoval
    );

    for (sql, key) in [
        (
            "UPDATE segments SET data=json_set(data,'$.text','private-new-segment') WHERE id=?1",
            "history-1700",
        ),
        (
            "UPDATE corrections SET data=json_set(data,'$.replacement_text','private-new-edit') WHERE id=?1",
            "late-edit",
        ),
        (
            "UPDATE runs SET data=json_set(data,'$.result.raw','private-new-result') WHERE id=?1",
            run,
        ),
        (
            "UPDATE meeting_notes_revisions SET data=json_set(data,'$.notes','private-new-notes') WHERE id=?1",
            "review-note",
        ),
        (
            "UPDATE recordings SET generated_title='private-new-title' WHERE id=?1",
            &seed.id,
        ),
        (
            "UPDATE recordings SET original=json_object('transcript','private-new-import') WHERE id=?1",
            &seed.id,
        ),
    ] {
        change(&library.pool, sql, key).await;
        let current = exact.inspect(&seed.id, scope).await.unwrap();
        assert_eq!(current.inventory.snapshot, previous.inventory.snapshot);
        assert_ne!(current.stamp, previous.stamp);
        previous = current;
    }
    let output = serde_json::to_string(&previous).unwrap();
    assert!(!output.contains("private-"));
    assert!(!output.contains(seed.path.to_str().unwrap()));
    eprintln!("exact database review serialized bytes: {}", output.len());
}

#[tokio::test]
async fn scoped_bindings_reject_foreign_embedded_links_without_adopting_other_rows() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    let exact = service(&library).await;
    let scope = ContentInventoryScope::WholeRecording;
    let predecessor = exact.inspect(&seed.id, scope).await.unwrap();
    sqlx::query("UPDATE segments SET data=json_set(data,'$.text','changed unrelated text') WHERE recording_id=?1")
        .bind(&other.id).execute(&library.pool).await.unwrap();
    let isolated = exact.inspect(&seed.id, scope).await.unwrap();
    assert_ne!(
        predecessor.inventory.snapshot.observed_revision,
        isolated.inventory.snapshot.observed_revision
    );
    assert_eq!(predecessor.stamp, isolated.stamp);

    let (candidate_id, revision) = super::content_inventory::run_preview_with_model(
        &library,
        &seed,
        "private-preview",
        "whisper-base.en",
    )
    .await;
    TranscriptDecisionService::new(library.store.clone(), library.store.clone())
        .decide_candidate(DecideCandidateInput {
            recording_id: seed.id.clone(),
            candidate_id,
            expected_revision: revision,
            decision: CandidateDecision::Discard,
        })
        .await
        .unwrap();
    let before = exact.inspect(&seed.id, scope).await.unwrap();
    sqlx::query(
        "UPDATE transcript_candidate_decisions SET run_ids=json_array(?2) WHERE recording_id=?1",
    )
    .bind(&seed.id)
    .bind(&other.run)
    .execute(&library.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE segments SET data=json_set(data,'$.track_id',?2) WHERE recording_id=?1")
        .bind(&seed.id)
        .bind(&other.track)
        .execute(&library.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE recordings SET metadata=json_set(metadata,'$.analysis_history',json_array(json_object(
        'recording_id',?2,'sources',json_array()))) WHERE id=?1")
        .bind(&seed.id).bind(&other.id).execute(&library.pool).await.unwrap();
    let after = exact.inspect(&seed.id, scope).await.unwrap();
    assert_ne!(before.stamp, after.stamp);
    assert_eq!(
        after.bindings.issues[&ContentBindingIssue::CandidateDecision],
        1
    );
    assert!(after.bindings.issues[&ContentBindingIssue::TranscriptSegment] >= 2);
    assert_eq!(
        after.bindings.issues[&ContentBindingIssue::WorkflowCheckpoint],
        1
    );
    assert!(!serde_json::to_string(&after).unwrap().contains(&other.id));
}

#[tokio::test]
async fn revalidation_uses_the_supplied_writer_and_detects_unversioned_journal_changes() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let plan = review(&library, &seed).await;
    let exact = service(&library).await;
    let scope = ContentInventoryScope::WholeRecording;
    let before = exact.inspect(&seed.id, scope).await.unwrap();
    let mut unit = library
        .store
        .begin_audio_removal_revalidation()
        .await
        .unwrap();
    assert!(matches!(
        library
            .store
            .revalidate_content_review(&mut unit, &before.stamp)
            .await
            .unwrap(),
        ContentReviewFreshness::Unchanged(_)
    ));
    let reserved = library
        .store
        .reserve_audio_removal(&mut unit, &plan, NOW)
        .await
        .unwrap();
    assert!(reserved.is_some());
    assert!(matches!(
        library
            .store
            .revalidate_content_review(&mut unit, &before.stamp)
            .await
            .unwrap(),
        ContentReviewFreshness::Changed
    ));
    assert_eq!(
        exact.inspect(&seed.id, scope).await.unwrap().stamp,
        before.stamp
    );
    drop(unit);
    assert_eq!(
        exact.inspect(&seed.id, scope).await.unwrap().stamp,
        before.stamp
    );

    super::owned_audio_settlement::stage(&library, &plan).await;
    let staged = exact.inspect(&seed.id, scope).await.unwrap();
    assert_eq!(
        staged.treatment.live_audio_journals,
        ContentTreatment::ProtectLiveRecovery
    );
    assert!(
        staged
            .inventory
            .dependencies
            .contains(&InventoryDependency::LiveAudioJournal)
    );
    change(
        &library.pool,
        "UPDATE owned_audio_recovery_entries SET updated_at_ms=updated_at_ms+1 WHERE plan_id=?1",
        &plan.evidence.id,
    )
    .await;
    let updated = exact.inspect(&seed.id, scope).await.unwrap();
    assert_eq!(updated.inventory.snapshot, staged.inventory.snapshot);
    assert_ne!(updated.stamp, staged.stamp);
    assert!(
        !updated
            .bindings
            .issues
            .contains_key(&ContentBindingIssue::AudioJournal)
    );

    AudioRestorationService::new(
        library.store.clone(),
        super::owned_audio_settlement::locking(&library),
    )
    .restore(super::locked_audio_review::approval(&plan), NOW + 10)
    .await
    .unwrap();
    let retired = exact.inspect(&seed.id, scope).await.unwrap();
    assert_eq!(
        retired.treatment.live_audio_journals,
        ContentTreatment::Absent
    );
    assert_eq!(
        retired.treatment.terminal_audio_journals,
        ContentTreatment::ReviewTerminalRetirement
    );
    assert_ne!(retired.stamp, updated.stamp);
    let transcript = exact
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    assert_eq!(
        transcript.treatment.terminal_audio_journals,
        ContentTreatment::PreserveHistoricalEvidence
    );
}

#[tokio::test]
async fn mixed_and_ambiguous_cleanup_history_and_protection_bind_the_review() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    let exact = service(&library).await;
    let scope = ContentInventoryScope::WholeRecording;
    let before = exact.inspect(&seed.id, scope).await.unwrap();
    let foreign = scratch(&library, &other.run, "request.json");
    save_cleanup(
        &library,
        review_id(1),
        vec![foreign.clone()],
        CleanupState::Reviewed,
    )
    .await;
    assert_eq!(
        exact.inspect(&seed.id, scope).await.unwrap().stamp,
        before.stamp
    );

    let selected = scratch(&library, &seed.run, "request.json");
    let mixed = save_cleanup(
        &library,
        review_id(2),
        vec![selected, foreign],
        CleanupState::Staged,
    )
    .await;
    let reviewed = exact.inspect(&seed.id, scope).await.unwrap();
    assert_eq!(reviewed.bindings.scratch_reviews, 1);
    assert_eq!(
        reviewed.bindings.issues[&ContentBindingIssue::MixedScratchReview],
        1
    );
    assert_eq!(
        reviewed.bindings.issues[&ContentBindingIssue::LiveScratchRecovery],
        1
    );
    assert!(
        !reviewed
            .bindings
            .issues
            .contains_key(&ContentBindingIssue::UnresolvedScratchReview)
    );
    change(
        &library.pool,
        "UPDATE cleanup_reviews SET data=json_set(data,'$.state','restoring') WHERE id=?1",
        &mixed.id,
    )
    .await;
    let touched = exact.inspect(&seed.id, scope).await.unwrap();
    assert_eq!(reviewed.inventory.snapshot, touched.inventory.snapshot);
    assert_eq!(reviewed.bindings, touched.bindings);
    assert_ne!(reviewed.stamp, touched.stamp);

    change(&library.pool, "UPDATE cleanup_reviews SET data=json_set(data,'$.files[1].run_id','missing-run') WHERE id=?1", &mixed.id).await;
    let unknown = exact.inspect(&seed.id, scope).await.unwrap();
    assert_eq!(
        unknown.bindings.issues[&ContentBindingIssue::UnresolvedScratchReview],
        1
    );
    assert_ne!(unknown.stamp, touched.stamp);

    library.profile().await;
    library.enroll(&seed).await;
    sqlx::query("INSERT INTO content_protection (recording_id, keep_indefinitely) VALUES (?1, 1)")
        .bind(&seed.id)
        .execute(&library.pool)
        .await
        .unwrap();
    let protected = exact.inspect(&seed.id, scope).await.unwrap();
    assert_ne!(protected.stamp, unknown.stamp);
    assert!(
        protected
            .inventory
            .dependencies
            .contains(&InventoryDependency::RecordingProtection)
    );
    assert!(
        protected
            .inventory
            .dependencies
            .contains(&InventoryDependency::LinkedEnrollment)
    );
    assert_eq!(
        protected.treatment.linked_enrollment,
        ContentTreatment::Preserve
    );
    assert_eq!(protected.bindings.linked_voice_examples, 1);
}

#[tokio::test]
async fn concurrent_database_edits_cannot_mix_two_committed_states_in_one_stamp() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    async fn publish(library: &Library, id: &str, marker: &str) {
        let mut tx = library.pool.begin().await.unwrap();
        sqlx::query("UPDATE recordings SET title_override=?2 WHERE id=?1")
            .bind(id)
            .bind(marker)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE segments SET data=json_set(data,'$.text',?2) WHERE recording_id=?1")
            .bind(id)
            .bind(marker)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    let exact = service(&library).await;
    let scope = ContentInventoryScope::TranscriptOnly;
    publish(&library, &seed.id, "snapshot alpha").await;
    let alpha = exact.inspect(&seed.id, scope).await.unwrap().stamp;
    publish(&library, &seed.id, "snapshot omega").await;
    let omega = exact.inspect(&seed.id, scope).await.unwrap().stamp;
    assert_ne!(alpha, omega);
    let reader = async {
        for _ in 0..12 {
            let stamp = exact.inspect(&seed.id, scope).await.unwrap().stamp;
            assert!(stamp == alpha || stamp == omega);
        }
    };
    let writer = async {
        for _ in 0..12 {
            publish(&library, &seed.id, "snapshot alpha").await;
            publish(&library, &seed.id, "snapshot omega").await;
        }
    };
    tokio::join!(reader, writer);
}

#[tokio::test]
async fn exact_review_queries_walk_scoped_parent_and_child_indexes() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    for (source, index) in [
        (
            include_str!("../../src/storage/exact_review_segment.sql"),
            "segments_recording_id",
        ),
        (
            include_str!("../../src/storage/exact_review_correction.sql"),
            "corrections_segment",
        ),
        (
            include_str!("../../src/storage/exact_review_resolution.sql"),
            "resolutions_suggestion",
        ),
        (
            include_str!("../../src/storage/exact_review_audio_release.sql"),
            "owned_audio_removal_plans_recording",
        ),
        (
            include_str!("../../src/storage/exact_review_enrollment_track.sql"),
            "voice_examples_track_ref",
        ),
    ] {
        let query = format!("EXPLAIN QUERY PLAN {source}");
        let plan: Vec<String> = sqlx::query(&query)
            .bind(&seed.id)
            .fetch_all(&library.pool)
            .await
            .unwrap()
            .iter()
            .map(|row| sqlx::Row::get(row, "detail"))
            .collect();
        assert!(
            plan.iter()
                .any(|row| row.contains("SEARCH") && row.contains(index)),
            "{plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|row| row.contains("TEMP B-TREE FOR ORDER BY")),
            "{plan:?}"
        );
    }
}
