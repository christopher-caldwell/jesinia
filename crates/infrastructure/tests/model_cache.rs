use parakeet_application::{LocalModels, RecordingSource, processing::*};
use parakeet_domain::ProcessingRun;
use parakeet_infrastructure::{
    artifacts::MacParakeetArtifacts, models::ModelFiles, speech::LocalSpeech,
};
use serde_json::json;
use std::{path::PathBuf, sync::Arc};

/// Explicit opt-in; uses installed local model copies and public audio, never downloads.
#[tokio::test]
#[ignore = "requires explicit local model probe root and public audio; includes 75s idle expiry"]
async fn real_model_reuse_verification_and_idle_expiry() {
    let root = PathBuf::from(
        std::env::var_os("PARAKEET_MODEL_PROBE_ROOT").expect("explicit model copies root"),
    );
    let audio = PathBuf::from(
        std::env::var_os("PARAKEET_MODEL_PROBE_AUDIO").expect("explicit public audio"),
    );
    let models = Arc::new(ModelFiles::new(root.clone()));
    assert!(models.verify("whisper-base.en").await.unwrap().verified);
    assert!(
        models
            .verify("speakrs-community-1-cpu")
            .await
            .unwrap()
            .verified
    );
    let (engine, track, request, run) = probe(models, &audio).await;
    let track = &track;
    let cold = engine.process(&request, track, &run).await.unwrap();
    let warm = engine.process(&request, track, &run).await.unwrap();
    assert_eq!(cold.metrics["model_context_reused"], false);
    assert_eq!(warm.metrics["model_context_reused"], true);
    assert_eq!(
        cold.segments
            .iter()
            .map(|s| (&s.text, s.start_ms, s.end_ms))
            .collect::<Vec<_>>(),
        warm.segments
            .iter()
            .map(|s| (&s.text, s.start_ms, s.end_ms))
            .collect::<Vec<_>>()
    );
    let mut word_request = request.clone();
    word_request.word_timestamps = true;
    let word_first = engine.process(&word_request, track, &run).await.unwrap();
    let word_second = engine.process(&word_request, track, &run).await.unwrap();
    assert_eq!(word_first.metrics["model_context_reused"], true);
    assert_eq!(word_second.metrics["model_context_reused"], true);
    let word_evidence = |output: &EngineOutput| {
        output
            .segments
            .iter()
            .map(|s| s.evidence["words"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(word_evidence(&word_first), word_evidence(&word_second));
    assert!(word_first.segments.iter().any(|s| {
        s.evidence["words"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    }));
    let segment_again = engine.process(&request, track, &run).await.unwrap();
    assert_eq!(
        cold.segments
            .iter()
            .map(|s| (&s.text, s.start_ms, s.end_ms))
            .collect::<Vec<_>>(),
        segment_again
            .segments
            .iter()
            .map(|s| (&s.text, s.start_ms, s.end_ms))
            .collect::<Vec<_>>()
    );
    let embedding = EmbeddingRequest {
        track: track.clone(),
        start_ms: 0,
        end_ms: track.duration_ms.unwrap().min(10_000),
        model: "speakrs-community-1-cpu".into(),
        yields_to_dictation: false,
    };
    let ecold = engine.embed(&embedding).await.unwrap();
    let ewarm = engine.embed(&embedding).await.unwrap();
    assert_eq!(ecold.metrics["model_context_reused"], false);
    assert_eq!(ewarm.metrics["model_context_reused"], true);
    assert!(parakeet_domain::recognition::cosine(&ecold.vector, &ewarm.vector).unwrap() > 0.999999);
    let receipt = root.join("whisper-base.en/verified.json");
    let saved = std::fs::read(&receipt).unwrap();
    std::fs::remove_file(&receipt).unwrap();
    assert!(engine.process(&request, track, &run).await.is_err());
    std::fs::write(&receipt, saved).unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(75)).await;
    let expired = engine.process(&request, track, &run).await.unwrap();
    let eexpired = engine.embed(&embedding).await.unwrap();
    assert_eq!(expired.metrics["model_context_reused"], false);
    assert_eq!(eexpired.metrics["model_context_reused"], false);
    println!(
        "{}",
        json!({"asr_cold":cold.metrics,"asr_warm":warm.metrics,"embedding_cold":ecold.metrics,"embedding_warm":ewarm.metrics,"asr_identical_text_and_times":true,"word_timing_repeat_stable":true,"switching_back_preserves_segment_output":true,"embedding_cosine_above_0_999999":true,"invalid_verification_refused_while_cached":true,"idle_expiry_tested_seconds":75,"both_models_reloaded_after_expiry":true})
    );
}

async fn probe(
    models: Arc<ModelFiles>,
    audio: &std::path::Path,
) -> (
    LocalSpeech,
    parakeet_domain::AudioTrack,
    RunProcessingInput,
    ProcessingRun,
) {
    let root = &models.root;
    let bundle = MacParakeetArtifacts.import_file(audio).await.unwrap();
    let track = &bundle.tracks[0];
    let reservation =
        parakeet_infrastructure::priority::select_reservation(None, None, false, root).unwrap();
    let engine = LocalSpeech::new(
        models.clone(),
        PathBuf::from("unused-native-helper"),
        reservation,
    );
    let request = RunProcessingInput {
        recording_id: bundle.recording.id.clone(),
        track_id: track.id.clone(),
        model: "whisper-base.en".into(),
        start_ms: 0,
        duration_ms: Some(track.duration_ms.unwrap().min(20_000)),
        word_timestamps: false,
    };
    let run = ProcessingRun {
        id: parakeet_application::new_id(),
        recording_id: request.recording_id.clone(),
        kind: "transcription".into(),
        model: request.model.clone(),
        model_revision: "probe".into(),
        status: "running".into(),
        started_at: parakeet_application::now(),
        completed_at: None,
        configuration: json!({}),
        result: json!({}),
        error: None,
    };

    (engine, track.clone(), request, run)
}

#[tokio::test]
#[ignore = "requires an already verified Whisper Base model and explicit local audio"]
async fn dictation_latency() {
    let root = PathBuf::from(std::env::var_os("PARAKEET_MODEL_PROBE_ROOT").unwrap());
    let audio = PathBuf::from(std::env::var_os("PARAKEET_MODEL_PROBE_AUDIO").unwrap());
    let models = Arc::new(ModelFiles::new(root));
    let (mut engine, track, request, run) = probe(models.clone(), &audio).await;
    let mut reference = None;
    for pass in 0..4 {
        if pass == 1 {
            // Prove first-use reuse on a fresh engine, independent of the baseline run.
            drop(engine);
            engine = probe(models.clone(), &audio).await.0;
            let start = std::time::Instant::now();
            assert_eq!(
                engine.warm_dictation(&request.model).await.unwrap(),
                PreloadState::Loaded
            );
            println!("preload={:?}", start.elapsed());
        }
        let result = engine.process(&request, &track, &run).await.unwrap();
        let text: Vec<_> = result
            .segments
            .iter()
            .map(|s| (s.text.clone(), s.start_ms, s.end_ms))
            .collect();
        assert!(!text.is_empty());
        assert!(
            reference.get_or_insert_with(|| text.clone()) == &text,
            "text or segment times changed"
        );
        assert_eq!(result.metrics["model_context_reused"], pass != 0);
        let wait = result.metrics["model_wait_seconds"].as_f64().unwrap();
        assert!(wait >= 0.0);
        assert!(result.metrics["inference_seconds"].as_f64().unwrap() > 0.0);
        println!(
            "pass {pass} wait={wait} wall={} load={}",
            result.metrics["wall_seconds"], result.metrics["model_load_seconds"]
        );
    }
}

/// Run alone in a fresh process so other tests cannot inflate the footprint.
#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires verified Whisper Base English and 75 seconds of idle time"]
async fn dictation_footprint() {
    fn footprint() -> u64 {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::uninit();
        // SAFETY: the selected flavor matches the output buffer and a successful
        // proc_pid_rusage initializes it for our own process.
        unsafe {
            assert_eq!(
                libc::proc_pid_rusage(
                    libc::getpid(),
                    libc::RUSAGE_INFO_V2,
                    info.as_mut_ptr().cast()
                ),
                0
            );
            info.assume_init().ri_phys_footprint
        }
    }
    let root = PathBuf::from(std::env::var_os("PARAKEET_MODEL_PROBE_ROOT").unwrap());
    let reservation =
        parakeet_infrastructure::priority::select_reservation(None, None, false, &root).unwrap();
    let engine = LocalSpeech::new(
        Arc::new(ModelFiles::new(root)),
        "unused-native-helper".into(),
        reservation,
    );
    println!("baseline_bytes={}", footprint());
    for action in ["preload", "refresh"] {
        let started = std::time::Instant::now();
        let status = engine.warm_dictation("whisper-base.en").await.unwrap();
        assert_eq!(
            status,
            if action == "preload" {
                PreloadState::Loaded
            } else {
                PreloadState::Reused
            }
        );
        println!(
            "{action}_seconds={} footprint_bytes={}",
            started.elapsed().as_secs_f64(),
            footprint()
        );
    }
    tokio::time::sleep(std::time::Duration::from_secs(75)).await;
    println!("idle_bytes={}", footprint());
    assert_eq!(
        engine.warm_dictation("whisper-base.en").await.unwrap(),
        PreloadState::Loaded
    );
    println!("reloaded_bytes={}", footprint());
    drop(engine);
}

#[tokio::test]
async fn preload_reports_contention_and_never_installs_missing_weights() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let models = Arc::new(ModelFiles::new(root.join("models")));
    let reservation =
        parakeet_infrastructure::priority::select_reservation(None, None, false, root).unwrap();
    let engine = LocalSpeech::new(models.clone(), "unused".into(), reservation.clone());
    let warm = || engine.warm_dictation("whisper-base.en");
    assert_eq!(
        engine.warm_dictation("other").await.unwrap(),
        PreloadState::Unsupported
    );
    let lease = models.acquire().unwrap();
    assert_eq!(warm().await.unwrap(), PreloadState::Busy);
    drop(lease);
    let claim = reservation.reserve().await.unwrap();
    assert_eq!(warm().await.unwrap(), PreloadState::Reserved);
    drop(claim);
    assert_eq!(warm().await.unwrap(), PreloadState::Unverified);
    assert!(!models.root.join("whisper-base.en").exists());
    for state in [
        PreloadState::Busy,
        PreloadState::Reserved,
        PreloadState::Unverified,
        PreloadState::Failed,
    ] {
        assert_eq!(state.refresh_seconds(), 5);
    }
    assert_eq!(PreloadState::Reused.refresh_seconds(), 30);
}

#[tokio::test]
#[ignore = "requires verified Whisper Base (selected) and Small, plus explicit speech audio"]
async fn meeting_context_leaves_dictation_warm() {
    use parakeet_application::processing_control::{ModelPriority, ProcessingControl};
    let root = PathBuf::from(std::env::var_os("PARAKEET_MODEL_PROBE_ROOT").unwrap());
    let audio = PathBuf::from(std::env::var_os("PARAKEET_MODEL_PROBE_AUDIO").unwrap());
    let models = Arc::new(ModelFiles::new(root));
    let (engine, track, mut request, mut run) = probe(models.clone(), &audio).await;
    assert_eq!(models.selection().await.unwrap().asr, request.model);
    assert_eq!(
        engine.warm_dictation(&request.model).await.unwrap(),
        PreloadState::Loaded
    );
    for (model, reused) in [
        ("whisper-base.en", true),
        ("whisper-small.en", false),
        ("whisper-small.en", false),
        ("whisper-base.en", true),
    ] {
        request.model = model.into();
        run.model = model.into();
        run.id = parakeet_application::new_id();
        let control = ProcessingControl::for_meeting(ModelPriority::Background);
        let output = engine
            .process_controlled(&request, &track, &run, control)
            .await
            .unwrap();
        assert!(!output.segments.is_empty());
        assert_eq!(output.metrics["model_context_reused"], reused, "{model}");
    }
    assert_eq!(
        engine.warm_dictation(&request.model).await.unwrap(),
        PreloadState::Reused
    );
}
