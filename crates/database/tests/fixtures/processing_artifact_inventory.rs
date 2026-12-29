use super::*;
use parakeet_application::storage::content::{
    capture_inventory::CaptureInventoryStatus, inventory::ContentInventoryScope,
    processing_inventory::*,
};
use parakeet_infrastructure::{
    native::LocalCaptureSourceInspection, storage::LocalProcessingArtifactInspection,
};
use sha2::{Digest, Sha256};

fn adapter(library: &Library) -> LocalProcessingArtifactInspection {
    LocalProcessingArtifactInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    }
}

async fn service(
    library: &Library,
    inspection: impl ProcessingArtifactInspection + 'static,
) -> ProcessingInventoryService<SqliteStore> {
    ProcessingInventoryService::new(
        Arc::new(SqliteStore::new(
            open_read_only(&library.database).await.unwrap(),
        )),
        Arc::new(LocalCaptureSourceInspection::new(library.root.clone())),
        Arc::new(inspection),
    )
}

pub(super) fn id(n: usize) -> String {
    format!("ffff0000-0000-4000-8000-{n:012x}")
}

pub(super) const WHISPER: &str = "whisper-base.en";
pub(super) const PARAKEET: &str = "parakeet-tdt-0.6b-v3";
pub(super) const NEMOTRON: &str = "nemotron3-offline";

pub(super) async fn add_run(library: &Library, seed: &Seed, id: &str, model: &str, status: &str) {
    let record = json!({
        "id":id, "recording_id":seed.id, "kind":"transcription", "status":status, "model":model,
        "configuration":{
            "request":{"recording_id":seed.id,"track_id":seed.track,"model":model,"start_ms":0},
            "track":{"id":seed.track,"recording_id":seed.id,"path":"private-config-path"}
        },
        "result":{"raw":{"text":"private-processing-result"}}
    });
    sqlx::query(
        "INSERT INTO runs(id,recording_id,kind,status,data) VALUES(?1,?2,'transcription',?3,?4)",
    )
    .bind(id)
    .bind(&seed.id)
    .bind(status)
    .bind(record.to_string())
    .execute(&library.pool)
    .await
    .unwrap();
}

pub(super) fn work(library: &Library, id: &str) -> PathBuf {
    library.root.join("models/work").join(id)
}

pub(super) fn checkpoint(dir: &Path, seed: &Seed, run: &str, model: &str, n: usize) {
    let runtime = match model {
        PARAKEET => "parakeet-rs-0.5.0:tdt-v3:cpu-int8:threads4:20000ms:no-overlap:tokens-v1",
        _ => {
            "whisper-rs-0.16.0:en:beam5:threads4:temp0:no-context:60000ms:no-overlap:token-whitespace-v1"
        }
    };
    let payload = json!({
        "run_id":run, "request":{"model":model,"recording_id":seed.id,"track_id":seed.track}, "runtime":runtime, "chunk_index":n,
        "segments":[{"text":"private-checkpoint-content"}], "raw":[]
    }).to_string();
    let hash = format!("{:x}", Sha256::digest(payload.as_bytes()));
    fs::write(
        dir.join(format!("chunk-{n:04}.json")),
        format!(r#"{{"version":2,"sha256":"{hash}","payload":{payload}}}"#),
    )
    .unwrap();
}

fn count(
    result: &ProcessingFilesystemEvidence,
    kind: ProcessingArtifactKind,
    state: ProcessingArtifactState,
) -> u64 {
    result
        .artifacts
        .get(&kind)
        .and_then(|counts| counts.get(&state))
        .copied()
        .unwrap_or(0)
}

#[tokio::test]
async fn late_runs_and_long_checkpoint_sequences_remain_visible_without_leaking_text() {
    use ProcessingArtifactKind::*;
    use ProcessingArtifactState::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    for n in 0..135 {
        add_run(&library, &seed, &id(n), WHISPER, "interrupted").await;
    }
    let last = id(135);
    add_run(&library, &seed, &last, PARAKEET, "completed").await;
    let dir = work(&library, &last).join("parakeet-chunks");
    fs::create_dir_all(&dir).unwrap();
    for n in 0..360 {
        checkpoint(&dir, &seed, &last, PARAKEET, n);
    }
    fs::write(dir.join("chunk-0359.json.partial"), "private-partial").unwrap();
    fs::write(dir.join("chunk-0360.json"), "private-unknown").unwrap();

    let whisper_run = id(134);
    let whisper = work(&library, &whisper_run).join("whisper-chunks");
    fs::create_dir_all(&whisper).unwrap();
    checkpoint(&whisper, &seed, &whisper_run, WHISPER, 119);
    fs::write(whisper.join("chunk-0000.json"), b"bad checkpoint").unwrap();

    let foreign_run = id(200);
    add_run(&library, &other, &foreign_run, WHISPER, "failed").await;
    let foreign = work(&library, &foreign_run).join("whisper-chunks");
    fs::create_dir_all(&foreign).unwrap();
    checkpoint(&foreign, &other, &foreign_run, WHISPER, 0);
    let unregistered = work(&library, &id(201)).join("whisper-chunks");
    fs::create_dir_all(&unregistered).unwrap();
    checkpoint(&unregistered, &other, &id(201), WHISPER, 0);

    let inspect = service(&library, adapter(&library)).await;
    let started = std::time::Instant::now();
    let complete = inspect
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    eprintln!("processing inventory: {} ms", started.elapsed().as_millis());
    let result = &complete.processing;
    assert_eq!(result.runs, 137);
    assert_eq!(result.runs_with_absent_directory, 135);
    assert_eq!(
        result.configurations[&ProcessingConfigurationEvidence::BoundRequest],
        136
    );
    assert_eq!(result.database_raw_results, 136);
    assert!(result.potential_transcript_copy);
    assert_eq!(count(result, ParakeetChunk, PotentialReplay), 360);
    assert_eq!(count(result, WhisperChunk, PotentialReplay), 1);
    assert_eq!(count(result, WhisperChunk, Malformed), 1);
    assert_eq!(count(result, IncompleteArtifact, Observed), 1);
    assert_eq!(count(result, UnattributedEntry, Uncertain), 1);
    assert!(!result.changed_during_inspection);
    assert_eq!(complete.recording.database.snapshot.runs.runs, result.runs);
    let report = serde_json::to_string(&complete).unwrap();
    for excluded in [
        "private-",
        "chunk-0359",
        "models/work",
        &last,
        seed.path.to_str().unwrap(),
    ] {
        assert!(!report.contains(excluded), "{excluded}");
    }
    eprintln!("processing inventory report: {} bytes", report.len());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 362);
    assert!(!library.root.join("capture.lock").exists());
    assert!(!library.root.join("models/model-access.lock").exists());
    assert!(!library.root.join("fixture.db.processing-leases").exists());
}

#[tokio::test]
async fn scratch_request_paths_sources_and_aliases_are_classified_without_following_them() {
    use ProcessingArtifactKind::*;
    use ProcessingArtifactState::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    let run = id(1);
    let run_dir = work(&library, &run);
    add_run(&library, &seed, &run, NEMOTRON, "failed").await;
    fs::create_dir_all(&run_dir).unwrap();
    fs::hard_link(&seed.path, run_dir.join("audio.f32")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let outside_pcm = outside.path().join("private-original");
    fs::write(&outside_pcm, b"private-original-evidence").unwrap();
    fs::write(run_dir.join("request.json"), json!({
        "audio_f32":outside_pcm,"directory":library.root.join("models").join(NEMOTRON),"preset":"offline"
    }).to_string()).unwrap();
    symlink(outside.path(), run_dir.join("whisper-chunks")).unwrap();

    add_run(&library, &seed, "../escape", WHISPER, "failed").await;
    let unsafe_run = id(2);
    add_run(&library, &seed, &unsafe_run, WHISPER, "failed").await;
    symlink(outside.path(), work(&library, &unsafe_run)).unwrap();

    let late_alias = library.root.join("late-source-alias");
    symlink(run_dir.join("audio.f32"), &late_alias).unwrap();
    let tx = library.pool.begin().await.unwrap();
    let mut tx = tx;
    for n in 0..=(AUDIO_REFERENCE_BATCH_SIZE + 1) {
        let path = if n == AUDIO_REFERENCE_BATCH_SIZE + 1 {
            &late_alias
        } else {
            &other.path
        };
        sqlx::query(
            "INSERT INTO tracks(id,recording_id,data) VALUES(?1,?2,json_object('path',?3))",
        )
        .bind(format!("zzz-{n:05}"))
        .bind(&other.id)
        .bind(path.to_str().unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();

    let inspect = service(&library, adapter(&library)).await;
    let report = inspect
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let result = report.processing;
    assert_eq!(result.source_locator_conflicts, 1);
    assert_eq!(result.uncertain_runs, 2);
    assert_eq!(count(&result, DecodedAudio, Shared), 1);
    assert_eq!(count(&result, Request, Conflicting), 1);
    assert_eq!(count(&result, UnattributedEntry, Conflicting), 1);
    assert_eq!(
        fs::read(&outside_pcm).unwrap(),
        b"private-original-evidence"
    );
    assert_eq!(
        report.recording.capture.status,
        CaptureInventoryStatus::Uncertain
    );

    fs::write(run_dir.join("request.json"), json!({
        "audio_f32":run_dir.join("audio.f32"),"directory":library.root.join("models").join(NEMOTRON),"preset":"offline"
    }).to_string()).unwrap();
    let report = inspect
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    assert_eq!(count(&report.processing, Request, Observed), 1);
    assert_eq!(report.processing.source_locator_conflicts, 1);
}

#[tokio::test]
async fn read_only_inventory_observes_real_processing_lease_and_file_bounds() {
    use ProcessingArtifactKind::*;
    use ProcessingArtifactState::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let run = id(1);
    add_run(&library, &seed, &run, WHISPER, "failed").await;
    let dir = work(&library, &run).join("whisper-chunks");
    fs::create_dir_all(&dir).unwrap();
    fs::File::create(dir.join("chunk-0000.json"))
        .unwrap()
        .set_len(8 * 1024 * 1024 + 1)
        .unwrap();
    let owner = FileProcessingOwnership::for_database(&library.database).unwrap();
    let lease = owner.try_acquire(&run).await.unwrap().unwrap();
    let inspect = service(&library, adapter(&library)).await;
    let active = inspect
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap()
        .processing;
    assert_eq!(active.active_runs, 1);
    assert_eq!(count(&active, WhisperChunk, Uncertain), 1);
    drop(lease);
    let idle = inspect
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap()
        .processing;
    assert_eq!(idle.active_runs, 0);
    assert_eq!(count(&idle, WhisperChunk, ReadLimit), 1);
}

#[derive(Clone)]
struct ChangeAfterFirstBatch {
    native: LocalProcessingArtifactInspection,
    path: PathBuf,
    add_run: Option<(SqlitePool, String)>,
}

struct ChangeDuringScan {
    native: Box<dyn ProcessingArtifactScan>,
    change: Option<ChangeAfterFirstBatch>,
}

#[async_trait::async_trait]
impl ProcessingArtifactInspection for ChangeAfterFirstBatch {
    async fn start_processing_inventory(
        &self,
    ) -> Result<Box<dyn ProcessingArtifactScan>, CapabilityError> {
        Ok(Box::new(ChangeDuringScan {
            native: self.native.start_processing_inventory().await?,
            change: Some(self.clone()),
        }))
    }
}

#[async_trait::async_trait]
impl ProcessingArtifactScan for ChangeDuringScan {
    async fn observe_runs(
        &mut self,
        runs: Vec<ProcessingArtifactRun>,
        recheck: bool,
    ) -> Result<(), CapabilityError> {
        self.native.observe_runs(runs, recheck).await?;
        if let Some(change) = self.change.take() {
            fs::write(change.path, b"changed after inspection").unwrap();
            if let Some((pool, recording)) = change.add_run {
                sqlx::query("INSERT INTO runs VALUES(?1,?2,'transcription','running','{}')")
                    .bind(id(300))
                    .bind(recording)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        }
        Ok(())
    }

    async fn processing_source_references(
        &mut self,
        references: Vec<ContentAudioReference>,
    ) -> Result<ProcessingSourceReferences, CapabilityError> {
        self.native.processing_source_references(references).await
    }

    async fn finish(self: Box<Self>) -> Result<ProcessingFilesystemEvidence, CapabilityError> {
        self.native.finish().await
    }
}

#[tokio::test]
async fn prior_batch_file_changes_are_surfaced_and_database_churn_invalidates_the_report() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    for n in 0..PROCESSING_INVENTORY_BATCH + 5 {
        add_run(&library, &seed, &id(n), WHISPER, "failed").await;
    }
    let dir = work(&library, &id(0)).join("whisper-chunks");
    fs::create_dir_all(&dir).unwrap();
    checkpoint(&dir, &seed, &id(0), WHISPER, 0);
    let native = adapter(&library);
    let path = dir.join("chunk-0000.json");
    let changer = ChangeAfterFirstBatch {
        native,
        path,
        add_run: None,
    };
    let inspect = service(&library, changer.clone()).await;
    assert!(
        inspect
            .inspect(&seed.id, ContentInventoryScope::WholeRecording)
            .await
            .unwrap()
            .processing
            .changed_during_inspection
    );

    let inspect = service(
        &library,
        ChangeAfterFirstBatch {
            add_run: Some((library.pool.clone(), seed.id.clone())),
            ..changer
        },
    )
    .await;
    assert!(matches!(
        inspect
            .inspect(&seed.id, ContentInventoryScope::WholeRecording)
            .await,
        Err(InspectProcessingArtifactsError::Stale)
    ));
}

#[tokio::test]
async fn run_continuation_and_reference_join_use_indexes() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let run_plan: Vec<String> = sqlx::query(&format!(
        "EXPLAIN QUERY PLAN {}",
        include_str!("../../src/storage/processing_inventory_runs.sql")
    ))
    .bind(&seed.id)
    .bind(&seed.run)
    .bind(64_i64)
    .fetch_all(&library.pool)
    .await
    .unwrap()
    .iter()
    .map(|row| sqlx::Row::get(row, "detail"))
    .collect();
    assert!(
        run_plan
            .iter()
            .any(|line| line.contains("runs_recording_id") && line.contains("id>?")),
        "{run_plan:?}"
    );
    assert!(
        !run_plan.iter().any(|line| line.contains("TEMP B-TREE")),
        "{run_plan:?}"
    );
    let ref_plan: Vec<String> = sqlx::query(&format!(
        "EXPLAIN QUERY PLAN {}",
        include_str!("../../src/storage/processing_inventory_references.sql")
    ))
    .bind(&seed.id)
    .bind("[]")
    .fetch_all(&library.pool)
    .await
    .unwrap()
    .iter()
    .map(|row| sqlx::Row::get(row, "detail"))
    .collect();
    assert!(
        ref_plan
            .iter()
            .any(|line| line.contains("SEARCH r USING") && line.contains("id=?")),
        "{ref_plan:?}"
    );
}

#[tokio::test]
async fn discarded_and_superseded_run_artifacts_remain_in_scope() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let decisions = TranscriptDecisionService::new(library.store.clone(), library.store.clone());
    for decision in [
        CandidateDecision::Discard,
        CandidateDecision::Accept,
        CandidateDecision::Accept,
    ] {
        let (candidate_id, revision) = super::content_inventory::run_preview_with_model(
            &library,
            &seed,
            "private-preview",
            WHISPER,
        )
        .await;
        let receipt = decisions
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
        checkpoint(&folder, &seed, run, WHISPER, 0);
    }
    let inspect = service(&library, adapter(&library)).await;
    let report = inspect
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    assert_eq!(report.processing.database_raw_results, 3);
    assert_eq!(
        count(
            &report.processing,
            ProcessingArtifactKind::WhisperChunk,
            ProcessingArtifactState::PotentialReplay
        ),
        3
    );
    assert_eq!(
        report
            .recording
            .database
            .snapshot
            .transcript
            .candidate_decisions,
        3
    );
    assert_eq!(
        report
            .recording
            .database
            .snapshot
            .transcript
            .accepted_decisions,
        2
    );
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("private-preview")
    );
}
