use super::{
    capture_source_inventory::captured_sidecars,
    content_inventory::run_preview_with_model,
    exact_owned_files::{adapter, gate, services},
    locked_audio_review::review,
    owned_audio_settlement::stage,
    processing_artifact_inventory::{NEMOTRON, PARAKEET, WHISPER, add_run, checkpoint, id, work},
    recovery_artifact_inventory::{review_id, save_cleanup, scratch, scratch_stage},
    *,
};
use parakeet_application::{
    cleanup::CleanupState,
    storage::content::{
        artifact_inventory::{ArtifactNameState, LedgerNamePair, LedgerPhase},
        exact_files::*,
        exact_review::ExactContentReviewQueries,
        inventory::ContentInventoryScope,
        processing_inventory::ProcessingArtifactKind,
    },
};
use sqlx::Row;
use std::{
    collections::BTreeMap,
    io::{Seek, SeekFrom, Write},
};

const PCM_BYTES: u64 = 40 * 1024 * 1024 + 4;

#[tokio::test]
async fn exact_cleanup_pages_find_late_claims_across_unrelated_history() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    let mut expected = BTreeMap::new();
    for ordinal in 0..130 {
        let run = id(ordinal);
        add_run(&library, &seed, &run, WHISPER, "interrupted").await;
        let file = scratch(&library, &run, "request.json");
        expected.insert(run, file.clone());
        save_cleanup(
            &library,
            review_id(ordinal as u64),
            vec![file],
            CleanupState::Reviewed,
        )
        .await;
    }
    let foreign = scratch(&library, &other.run, "request.json");
    for ordinal in 200..456 {
        save_cleanup(
            &library,
            review_id(ordinal),
            vec![foreign.clone()],
            CleanupState::Reviewed,
        )
        .await;
    }
    save_cleanup(
        &library,
        review_id(900),
        vec![expected[&id(0)].clone()],
        CleanupState::Reviewed,
    )
    .await;
    save_cleanup(
        &library,
        review_id(901),
        vec![expected[&id(1)].clone(), foreign],
        CleanupState::Reviewed,
    )
    .await;

    let instructions = Arc::new(AtomicUsize::new(0));
    let measured = instructions.clone();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .after_connect(move |connection, _| {
            let measured = measured.clone();
            Box::pin(async move {
                connection
                    .lock_handle()
                    .await?
                    .set_progress_handler(1000, move || {
                        measured.fetch_add(1000, Ordering::Relaxed);
                        true
                    });
                Ok(())
            })
        })
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&library.database)
                .read_only(true),
        )
        .await
        .unwrap();
    let store = SqliteStore::new(pool.clone());
    let review = store
        .exact_content_review(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap()
        .unwrap();
    let mut snapshot = store
        .exact_file_inputs(&review.stamp)
        .await
        .unwrap()
        .unwrap();
    instructions.store(0, Ordering::Relaxed);
    let start = std::time::Instant::now();
    for _ in 0..2 {
        let mut after = None;
        let mut runs = 0;
        let mut run_pages = 0;
        loop {
            let page = snapshot.processing(after.as_deref()).await.unwrap();
            run_pages += 1;
            for input in page.items {
                runs += 1;
                let claims = input.cleanup_claims.unwrap();
                if let Some(file) = expected.get(&input.run.id) {
                    assert_eq!(claims, [file.relative_path.clone()].into());
                } else {
                    assert_eq!(input.run.id, seed.run);
                    assert!(claims.is_empty());
                }
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        assert_eq!((runs, run_pages), (131, 3));

        let mut after = None;
        let mut ledgers = 0;
        let mut ledger_pages = 0;
        loop {
            let page = snapshot.scratch(after.as_deref()).await.unwrap();
            ledger_pages += 1;
            for input in page.items {
                ledgers += 1;
                let input = input.unwrap();
                match input.attribution {
                    ScratchAttribution::Conflicting => assert!(
                        [review_id(0), review_id(1), review_id(900)].contains(&input.review.id)
                    ),
                    ScratchAttribution::Mixed => assert_eq!(input.review.id, review_id(901)),
                    ScratchAttribution::Scoped => {
                        assert_eq!(input.review.id, review_id(ledgers - 1))
                    }
                    ScratchAttribution::Unresolved => panic!("unexpected unresolved ledger"),
                }
                if [1, 2, 131].contains(&ledgers) {
                    assert!(matches!(input.attribution, ScratchAttribution::Conflicting));
                }
                if ledgers == 132 {
                    assert!(matches!(input.attribution, ScratchAttribution::Mixed));
                }
            }
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        assert_eq!((ledgers, ledger_pages), (132, 49));
    }
    let instructions = instructions.load(Ordering::Relaxed);
    eprintln!(
        "two exact cleanup passes: {} SQLite VM instructions (sampled), {} ms",
        instructions,
        start.elapsed().as_millis()
    );
    assert!(
        instructions < 2_000_000,
        "cleanup paging executed {instructions} VM instructions"
    );
    drop(snapshot);

    for (query, value) in [
        (
            include_str!("../../src/storage/exact_file_run_claims.sql"),
            id(0),
        ),
        (
            include_str!("../../src/storage/exact_file_scratch_conflict.sql"),
            expected[&id(0)].relative_path.clone(),
        ),
    ] {
        let plan = sqlx::query(&format!("EXPLAIN QUERY PLAN {query}"))
            .bind(json!([value]).to_string())
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.get::<String, _>("detail"))
            .collect::<Vec<_>>();
        eprintln!("Legacy lookup plan: {plan:?}");
        for step in ["SCAN c", "SCAN f VIRTUAL TABLE", "LIST SUBQUERY"] {
            assert_eq!(plan.iter().filter(|line| line.starts_with(step)).count(), 1);
        }
        assert!(
            !plan
                .iter()
                .any(|line| line.contains("CORRELATED") || line.contains("TEMP B-TREE"))
        );
    }
}

#[tokio::test]
async fn exact_cleanup_claim_overflow_and_oversized_names_are_local_to_each_run() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    for ordinal in 0..3 {
        add_run(&library, &seed, &id(ordinal), WHISPER, "interrupted").await;
    }
    for (ordinal, total) in [(0, 512), (1, 513)] {
        let run = id(ordinal);
        let template = scratch(&library, &run, "request.json");
        // Repeating a claim in another ledger does not increase the distinct count.
        let names = (0..total).chain([0]).collect::<Vec<_>>();
        for (batch, names) in names.chunks(128).enumerate() {
            let files = names
                .iter()
                .map(|n| {
                    let mut file = template.clone();
                    file.relative_path = format!("models/work/{run}/chunk-{n}.json");
                    file
                })
                .collect();
            save_cleanup(
                &library,
                review_id(10 * ordinal as u64 + batch as u64),
                files,
                CleanupState::Reviewed,
            )
            .await;
        }
    }
    let run = id(2);
    let mut oversized = scratch(&library, &run, "request.json");
    oversized.relative_path = format!("models/work/{run}/{}", "x".repeat(260));
    save_cleanup(
        &library,
        review_id(20),
        vec![oversized],
        CleanupState::Reviewed,
    )
    .await;

    let store = SqliteStore::new(open_read_only(&library.database).await.unwrap());
    let review = store
        .exact_content_review(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap()
        .unwrap();
    let mut snapshot = store
        .exact_file_inputs(&review.stamp)
        .await
        .unwrap()
        .unwrap();
    let page = snapshot.processing(None).await.unwrap();
    assert!(page.next.is_none());
    let claims = page
        .items
        .into_iter()
        .map(|item| (item.run.id, item.cleanup_claims.map(|names| names.len())))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        claims,
        [
            (id(0), Some(512)),
            (id(1), None),
            (id(2), None),
            (seed.run, Some(0))
        ]
        .into()
    );
}

fn request(library: &Library, run: &str, path: &Path) {
    fs::write(
        work(library, run).join("request.json"),
        json!({
            "directory":library.root.join("models").join(NEMOTRON),
            "audio_f32":path, "preset":"offline"
        })
        .to_string(),
    )
    .unwrap();
}

fn count(
    report: &ExactOwnedFileReview,
    kind: ProcessingArtifactKind,
    state: ArtifactNameState,
) -> u64 {
    report
        .processing
        .names
        .get(&kind)
        .and_then(|map| map.get(&state))
        .copied()
        .unwrap_or_default()
}

#[derive(Default)]
struct ViewNames {
    /// Retained only in disposable tests. Production consumers can process one group at a time.
    pages: usize,
    max: usize,
    present: Vec<(ExactAliasRole, String, u64)>,
    absent: Vec<(ExactAliasRole, String)>,
}

#[async_trait::async_trait]
impl ExactAliasObserver for ViewNames {
    async fn observe(
        &mut self,
        _snapshot: &mut dyn ExactFileInputs,
        names: &[ExactAliasCandidate<'_>],
    ) -> Result<(), CapabilityError> {
        self.pages += 1;
        self.max = self.max.max(names.len());
        for candidate in names {
            match &candidate.name {
                ExactAliasName::Present(name) => {
                    self.present
                        .push((candidate.role, name.relative_path.clone(), name.bytes))
                }
                ExactAliasName::Absent(name) => self
                    .absent
                    .push((candidate.role, name.relative_path.clone())),
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn exact_work_reaches_late_runs_and_late_chunks_and_hashes_large_decoded_pcm() {
    use ArtifactNameState::*;
    use ProcessingArtifactKind::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    for ordinal in 0..133 {
        add_run(&library, &seed, &id(ordinal), WHISPER, "interrupted").await;
    }
    let parakeet = id(134);
    add_run(&library, &seed, &parakeet, PARAKEET, "failed").await;
    let chunks = work(&library, &parakeet).join("parakeet-chunks");
    fs::create_dir_all(&chunks).unwrap();
    for index in 0..360 {
        checkpoint(&chunks, &seed, &parakeet, PARAKEET, index);
    }
    fs::write(
        chunks.join("chunk-0360.json"),
        b"private beyond supported layout",
    )
    .unwrap();
    let decoder = id(135);
    add_run(&library, &seed, &decoder, NEMOTRON, "failed").await;
    let pcm = work(&library, &decoder).join("audio.f32");
    fs::create_dir_all(pcm.parent().unwrap()).unwrap();
    fs::File::create(&pcm).unwrap().set_len(PCM_BYTES).unwrap();
    request(&library, &decoder, &pcm);
    let foreign = id(136);
    add_run(&library, &other, &foreign, NEMOTRON, "failed").await;
    let foreign_path = work(&library, &foreign).join("audio.f32");
    fs::create_dir_all(foreign_path.parent().unwrap()).unwrap();
    fs::write(&foreign_path, b"outside run").unwrap();

    // Publish, discard, then accept twice to leave a discarded and superseded history.
    for decision in [
        CandidateDecision::Discard,
        CandidateDecision::Accept,
        CandidateDecision::Accept,
    ] {
        let (candidate_id, revision) =
            run_preview_with_model(&library, &seed, "private synthetic history", WHISPER).await;
        let receipt = TranscriptDecisionService::new(library.store.clone(), library.store.clone())
            .decide_candidate(DecideCandidateInput {
                recording_id: seed.id.clone(),
                candidate_id,
                expected_revision: revision,
                decision,
            })
            .await
            .unwrap();
        let run = &receipt.run_ids[0];
        let folder = work(&library, run).join("whisper-chunks");
        fs::create_dir_all(&folder).unwrap();
        checkpoint(&folder, &seed, run, WHISPER, 119);
    }
    gate(&library).await;
    let (exact, files, physical) = services(&library, adapter(&library)).await;
    let reviewed = exact
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    let mut names = ViewNames::default();
    let start = std::time::Instant::now();
    let report = files
        .inspect_with_alias_observer(&reviewed.stamp, &physical, &mut names)
        .await
        .unwrap();
    eprintln!(
        "exact work review: {} ms, largest private observation page: {}",
        start.elapsed().as_millis(),
        names.max
    );
    assert_eq!(report.processing.runs, 139);
    assert_eq!(count(&report, Request, Verified), 1);
    assert_eq!(count(&report, DecodedAudio, Verified), 1);
    assert_eq!(count(&report, ParakeetChunk, Verified), 360);
    assert_eq!(count(&report, WhisperChunk, Verified), 3);
    assert_eq!(report.processing.unattributed_entries, 1);
    assert!(names.max <= 360);
    assert!(names.present.iter().any(|(role, path, bytes)| {
        matches!(role, ExactAliasRole::Processing(DecodedAudio))
            && path.ends_with("/audio.f32")
            && *bytes == PCM_BYTES
    }));
    assert!(
        !names
            .present
            .iter()
            .any(|(_, path, _)| path.contains(&foreign))
    );
    let output = serde_json::to_string(&report).unwrap();
    for private in [
        "models/work",
        "private synthetic",
        "chunk-0359",
        decoder.as_str(),
        "physical",
        "sha256",
    ] {
        assert!(!output.contains(private));
    }
    assert_eq!(fs::metadata(&pcm).unwrap().len(), PCM_BYTES);
    assert!(!library.root.join("fixture.db.processing-leases").exists());
}

#[tokio::test]
async fn exact_scratch_routes_each_claim_to_its_ledger_and_keeps_mixed_or_overlapping_out() {
    use ArtifactNameState::*;
    use ProcessingArtifactKind::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    let run = id(1);
    let mixed_run = id(2);
    let duplicate = id(3);
    for run in [&run, &mixed_run, &duplicate] {
        add_run(&library, &seed, run, NEMOTRON, "failed").await;
    }
    let foreign = scratch(&library, &other.run, "request.json");
    for n in 0..20 {
        save_cleanup(
            &library,
            review_id(n),
            vec![foreign.clone()],
            CleanupState::Reviewed,
        )
        .await;
    }
    let original = scratch(&library, &run, "request.json");
    let decoded = scratch(&library, &run, "audio.f32");
    // Two different paths in the same run have independent exact claims.
    let staged = save_cleanup(
        &library,
        review_id(22),
        vec![decoded],
        CleanupState::Applying,
    )
    .await;
    let parked = scratch_stage(&library, &staged, 0);
    save_cleanup(
        &library,
        review_id(23),
        vec![original],
        CleanupState::Restored,
    )
    .await;
    let mixed = scratch(&library, &mixed_run, "audio.f32");
    save_cleanup(
        &library,
        review_id(24),
        vec![foreign, mixed],
        CleanupState::NeedsAttention,
    )
    .await;
    let claimed_twice = scratch(&library, &duplicate, "audio.f32");
    for n in 25..27 {
        save_cleanup(
            &library,
            review_id(n),
            vec![claimed_twice.clone()],
            CleanupState::Reviewed,
        )
        .await;
    }
    gate(&library).await;
    let (exact, files, physical) = services(&library, adapter(&library)).await;
    let reviewed = exact
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let mut names = ViewNames::default();
    let report = files
        .inspect_with_alias_observer(&reviewed.stamp, &physical, &mut names)
        .await
        .unwrap();
    assert_eq!(report.mixed_scratch_reviews, 1);
    assert_eq!(report.unresolved_scratch_reviews, 3);
    assert_eq!(
        report.scratch[&LedgerPhase::Live].pairs[&LedgerNamePair::StagedOnly],
        1
    );
    assert_eq!(
        report.scratch[&LedgerPhase::Restored].pairs[&LedgerNamePair::OriginalOnly],
        1
    );
    assert_eq!(count(&report, Request, Verified), 0);
    assert_eq!(count(&report, DecodedAudio, Verified), 0);
    assert!(names.present.iter().any(|(role, _, _)| matches!(
        role,
        ExactAliasRole::ScratchOriginal(LedgerPhase::Restored)
    )));
    assert!(
        names
            .absent
            .iter()
            .any(|(role, _)| matches!(role, ExactAliasRole::ScratchOriginal(LedgerPhase::Live)))
    );
    assert!(
        !names
            .present
            .iter()
            .any(|(_, path, _)| path.contains(&mixed_run)
                || path.contains(&duplicate)
                || path.contains(&other.run))
    );
    assert!(parked.is_file());

    sqlx::query("UPDATE tracks SET data=json_set(data, '$.path', ?1) WHERE id=?2")
        .bind(parked.to_str().unwrap())
        .bind(&other.track)
        .execute(&library.pool)
        .await
        .unwrap();
    let aliased = exact
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let report = files.inspect(&aliased.stamp, &physical).await.unwrap();
    assert_eq!(report.aliases.conflicting_references, 1);

    fs::write(
        library.root.join(&staged.files[0].relative_path),
        "occupied by a different file",
    )
    .unwrap();
    let report = files.inspect(&aliased.stamp, &physical).await.unwrap();
    assert_eq!(
        report.scratch[&LedgerPhase::Live].pairs[&LedgerNamePair::BothOccupied],
        1
    );
    assert_eq!(report.scratch[&LedgerPhase::Live].original[&Conflict], 1);
    assert!(parked.is_file());
}

struct ReplaceAfterVerification {
    root: PathBuf,
    changed: bool,
}

#[async_trait::async_trait]
impl ExactAliasObserver for ReplaceAfterVerification {
    async fn observe(
        &mut self,
        _snapshot: &mut dyn ExactFileInputs,
        names: &[ExactAliasCandidate<'_>],
    ) -> Result<(), CapabilityError> {
        if self.changed {
            return Ok(());
        }
        for name in names {
            if let (
                ExactAliasRole::Processing(ProcessingArtifactKind::DecodedAudio),
                ExactAliasName::Present(file),
            ) = (&name.role, &name.name)
            {
                let path = self.root.join(&file.relative_path);
                let before = fs::metadata(&path).unwrap().modified().unwrap();
                let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
                file.seek(SeekFrom::End(-1)).unwrap();
                file.write_all(&[0xac]).unwrap();
                file.set_times(fs::FileTimes::new().set_modified(before))
                    .unwrap();
                self.changed = true;
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn replaced_linked_and_active_processing_names_fail_closed() {
    use ArtifactNameState::*;
    use ProcessingArtifactKind::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let run = id(1);
    add_run(&library, &seed, &run, NEMOTRON, "interrupted").await;
    let pcm = work(&library, &run).join("audio.f32");
    fs::create_dir_all(pcm.parent().unwrap()).unwrap();
    fs::write(&pcm, b"data").unwrap();
    request(&library, &run, &pcm);
    gate(&library).await;
    let (exact, files, physical) = services(&library, adapter(&library)).await;
    let reviewed = exact
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    let mut replace = ReplaceAfterVerification {
        root: library.root.clone(),
        changed: false,
    };
    assert!(matches!(
        files
            .inspect_with_alias_observer(&reviewed.stamp, &physical, &mut replace)
            .await,
        Err(InspectExactFilesError::Changed)
    ));
    assert!(replace.changed);

    let external = library.root.join("fixture-unattributed-pcm");
    fs::rename(&pcm, &external).unwrap();
    symlink(&external, &pcm).unwrap();
    let report = files.inspect(&reviewed.stamp, &physical).await.unwrap();
    assert_eq!(count(&report, DecodedAudio, SymbolicLink), 1);
    fs::rename(&pcm, library.root.join("fixture-symlink")).unwrap();
    fs::hard_link(&external, &pcm).unwrap();
    let report = files.inspect(&reviewed.stamp, &physical).await.unwrap();
    assert_eq!(count(&report, DecodedAudio, Shared), 1);

    let owner = FileProcessingOwnership::for_database(&library.database).unwrap();
    let lease = owner.try_acquire(&run).await.unwrap().unwrap();
    assert!(matches!(
        files.inspect(&reviewed.stamp, &physical).await,
        Err(InspectExactFilesError::Files)
    ));
    drop(lease);
}

#[tokio::test]
async fn guarded_alias_pages_include_audio_recovery_original_and_staged_names() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    let plan = review(&library, &seed).await;
    stage(&library, &plan).await;
    let (exact, files, physical) = services(&library, adapter(&library)).await;
    let reviewed = exact
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    let mut names = ViewNames::default();
    let report = files
        .inspect_with_alias_observer(&reviewed.stamp, &physical, &mut names)
        .await
        .unwrap();
    assert_eq!(report.live_journals, 1);
    assert!(names.present.iter().any(|(role, path, _)| matches!(
        role,
        ExactAliasRole::OwnedAudioStaging(_)
    )
        && path.starts_with(".owned-audio-recovery/")));
    assert!(names.absent.iter().any(|(role, path)| matches!(
        role,
        ExactAliasRole::OwnedAudioOriginal(_)
    ) && path.starts_with("captures/")));
    assert!(
        names
            .present
            .iter()
            .any(|(role, _, _)| matches!(role, ExactAliasRole::Capture(..)))
    );
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains(&plan.evidence.id)
    );
}
