use super::*;
use parakeet_application::transcripts::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
struct SpeechFixture(AtomicBool);
#[async_trait::async_trait]
impl SpeechProcessing for SpeechFixture {
    async fn process(
        &self,
        request: &RunProcessingInput,
        track: &AudioTrack,
        run: &ProcessingRun,
    ) -> Result<EngineOutput, CapabilityError> {
        assert_eq!(request.model, "whisper-base.en");
        assert_eq!(
            run.model_revision,
            parakeet_infrastructure::models::WHISPER_REV
        );
        assert!(run.configuration[TRANSCRIPT_CANDIDATE_KEY]["candidate_id"].is_string());
        if self.0.swap(false, Ordering::SeqCst) {
            return Err(CapabilityError::message("synthetic decoder failure"));
        }
        Ok(EngineOutput {
            segments: vec![TranscriptSegment {
                id: format!("{}:segment", run.id),
                recording_id: run.recording_id.clone(),
                run_id: run.id.clone(),
                track_id: Some(track.id.clone()),
                ordinal: 0,
                start_ms: Some(request.start_ms),
                end_ms: Some(request.start_ms + 100),
                text: "CLI synthetic ASR".into(),
                speaker_claim: None,
                evidence: json!({}),
            }],
            intervals: vec![],
            raw: json!([]),
            metrics: json!({}),
        })
    }
}

fn verified_model_fixture(root: &std::path::Path) {
    let dir = root.join("models/whisper-base.en");
    std::fs::create_dir_all(&dir).unwrap();
    let weight = dir.join("ggml-base.en.bin");
    std::fs::write(&weight, b"fixture only").unwrap();
    let metadata = weight.metadata().unwrap();
    let modified = metadata
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let catalog: Value = serde_json::from_str(include_str!(
        "../../infrastructure/src/model-checksums.json"
    ))
    .unwrap();
    let revision = parakeet_infrastructure::models::WHISPER_REV;
    std::fs::write(dir.join("installed.json"), json!({
        "id":"whisper-base.en", "revision":revision, "files": catalog["whisper-base.en"]["sha256"],
        "bytes":metadata.len(), "installed_at":"fixture", "upstream":null
    }).to_string()).unwrap();
    std::fs::write(
        dir.join("verified.json"),
        json!({
            "revision":revision, "files":{"ggml-base.en.bin":{"bytes":metadata.len(),
                "modified_unix_ns":modified.as_nanos().to_string()}}
        })
        .to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn cli_direct_whole_and_retry_use_explicit_candidate_settlement() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("parakeet.db");
    parakeet_database::create_empty(&db).await.unwrap();
    parakeet_database::migrate(&db).await.unwrap();
    let store = SqliteStore::new(parakeet_database::open_existing(&db).await.unwrap());
    verified_model_fixture(tmp.path());
    let audio = tmp.path().join("fixture.wav");
    let mut wave = Vec::new();
    wave.extend_from_slice(b"RIFF");
    wave.extend_from_slice(&64036u32.to_le_bytes());
    wave.extend_from_slice(b"WAVEfmt ");
    wave.extend_from_slice(&16u32.to_le_bytes());
    wave.extend_from_slice(&1u16.to_le_bytes());
    wave.extend_from_slice(&1u16.to_le_bytes());
    wave.extend_from_slice(&16000u32.to_le_bytes());
    wave.extend_from_slice(&32000u32.to_le_bytes());
    wave.extend_from_slice(&2u16.to_le_bytes());
    wave.extend_from_slice(&16u16.to_le_bytes());
    wave.extend_from_slice(b"data");
    wave.extend_from_slice(&64000u32.to_le_bytes());
    wave.resize(wave.len() + 64000, 0);
    std::fs::write(&audio, &wave).unwrap();
    let engine = Arc::new(SpeechFixture::default());
    let command = |args: &[&str]| {
        let mut argv = vec!["parakeet", "--data-root", tmp.path().to_str().unwrap()];
        argv.extend(args);
        execute(Cli::try_parse_from(argv).unwrap(), Some(engine.clone()))
    };

    let imported = command(&["meetings", "import", audio.to_str().unwrap()])
        .await
        .unwrap();
    let recording = imported["recordings"][0].as_str().unwrap();
    let detail = store.detail(recording).await.unwrap().unwrap();
    let track = detail.tracks[0].id.as_str();
    let first = command(&["transcribe-all", recording]).await.unwrap();
    let published = first[0]["id"].as_str().unwrap();
    assert_eq!(first[0]["transcript_publication"]["status"], "initialized");
    assert_eq!(
        first[0]["transcript_publication"]["run_ids"],
        json!([published])
    );
    assert!(
        store
            .transcript_candidate(recording)
            .await
            .unwrap()
            .is_none()
    );
    engine.0.store(true, Ordering::SeqCst);
    let excerpt = [
        "transcribe",
        recording,
        "--track",
        track,
        "--start-ms",
        "1000",
        "--duration-ms",
        "500",
    ];
    assert!(command(&excerpt).await.is_err());
    let candidate = store
        .transcript_candidate(recording)
        .await
        .unwrap()
        .unwrap();
    let failed = candidate.sources[0].run_id.as_deref().unwrap();
    let retried = command(&["jobs", "retry", failed]).await.unwrap();
    assert_eq!(retried["configuration"]["retry_of_run_id"], failed);
    assert_eq!(
        retried["transcript_publication"],
        json!({
            "status":"preview", "candidate_id": candidate.id,
            "state":"ineligible", "base_revision": candidate.base_revision
        })
    );
    assert_eq!(
        retried["configuration"][TRANSCRIPT_CANDIDATE_KEY]["candidate_id"],
        candidate.id
    );
    assert_eq!(retried["configuration"]["request"]["start_ms"], 1000);
    assert_eq!(retried["configuration"]["request"]["duration_ms"], 500);
    let kept = store.detail(recording).await.unwrap().unwrap();
    assert_eq!(kept.segments[0].run_id, published);
    assert_eq!(
        store
            .transcript_candidate(recording)
            .await
            .unwrap()
            .unwrap()
            .state,
        CandidateState::Ineligible
    );
    assert_eq!(kind(&command(&excerpt).await.unwrap_err()), "conflict");
    assert_eq!(std::fs::read(audio).unwrap(), wave);
}
