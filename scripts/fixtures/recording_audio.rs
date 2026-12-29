//! Shared disposable owned-audio fixtures for compiled CLI and headless GPUI.
use parakeet_application::{
    LibraryWrites,
    audio_locations::AudioFileIdentityReader,
    capture::CaptureSessionId,
    dictation::{DictationReceipt, DictationWrites, InsertionReport},
    jobs::OWNERSHIP_PROTOCOL,
    processing::RunProcessingInput,
    processing_control::CONTROL_PROTOCOL,
    storage::content::{audio_workflow::AudioReviewSelection, removal::*},
    transcripts::*,
};
use parakeet_database::SqliteStore;
use parakeet_domain::{
    AudioTrack, ImportBundle, ProcessingRun, Recording, TrackKind, TranscriptSegment,
    gestures::InsertionTarget,
};
use parakeet_infrastructure::{audio::LocalAudioIdentity, storage::LocalAudioRemovalLocking};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

const THEN: &str = "2026-01-01T00:00:00Z";
pub const WORDS: &str = "Synthetic retained audio removal transcript";

pub struct AudioFixture {
    pub recording: String,
    pub files: Vec<PathBuf>,
}

pub async fn seed(
    store: &SqliteStore,
    root: &Path,
    mode: &str,
    two_tracks: bool,
    external: Option<&Path>,
) -> AudioFixture {
    seed_inner(store, root, mode, two_tracks, external, false).await
}

pub async fn seed_retention(store: &SqliteStore, root: &Path, mode: &str) -> AudioFixture {
    seed_inner(store, root, mode, false, None, true).await
}

async fn seed_inner(
    store: &SqliteStore,
    root: &Path,
    mode: &str,
    two_tracks: bool,
    external: Option<&Path>,
    pcm: bool,
) -> AudioFixture {
    let session = CaptureSessionId::parse(&parakeet_application::new_id()).unwrap();
    let media = mode == "youtube";
    let failed = mode == "failed-dictation";
    let capture_mode = if failed { "dictation" } else { mode };
    let source_key = if media {
        format!("youtube:fixture-{}", session.as_str())
    } else {
        session.source_key()
    };
    let recording = if media {
        parakeet_domain::stable_id("recording", &source_key)
    } else {
        session.recording_id()
    };
    let mut files = Vec::new();
    let mut tracks = Vec::new();
    for (index, (kind, name)) in [
        (TrackKind::Microphone, "microphone-raw.caf"),
        (TrackKind::System, "system-raw.caf"),
    ]
    .into_iter()
    .take(if two_tracks { 2 } else { 1 })
    .enumerate()
    {
        let kind = if media { TrackKind::File } else { kind };
        let file = external.map(Path::to_path_buf).unwrap_or_else(|| {
            if media {
                root.join("media")
                    .join(format!("fixture-{}", session.as_str()))
                    .join("source.m4a")
            } else {
                root.join("captures").join(session.as_str()).join(name)
            }
        });
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        if pcm {
            let mut wav = Vec::from(&b"RIFF"[..]);
            wav.extend(32036u32.to_le_bytes());
            wav.extend(b"WAVEfmt ");
            wav.extend(16u32.to_le_bytes());
            wav.extend(1u16.to_le_bytes());
            wav.extend(1u16.to_le_bytes());
            wav.extend(16000u32.to_le_bytes());
            wav.extend(32000u32.to_le_bytes());
            wav.extend(2u16.to_le_bytes());
            wav.extend(16u16.to_le_bytes());
            wav.extend(b"data");
            wav.extend(32000u32.to_le_bytes());
            wav.resize(wav.len() + 32_000, 0);
            fs::write(&file, wav).unwrap();
        } else {
            fs::write(&file, format!("synthetic audio file {index}")).unwrap();
        }
        let file = file.canonicalize().unwrap();
        let identity = LocalAudioIdentity.identify(&file).await.unwrap();
        files.push(file.clone());
        tracks.push(AudioTrack {
            id: format!("{recording}-{index}"),
            recording_id: recording.clone(),
            path: file.to_str().unwrap().into(),
            kind,
            start_offset_ms: Some(0),
            sample_rate: Some(16000),
            duration_ms: Some(1000),
            available: true,
            size_bytes: Some(identity.size_bytes),
            modified_unix_ms: Some(identity.modified_unix_ms),
            provenance: json!({"ownership":if external.is_some() { "external_read_only" } else { "application_owned" }, "content_sha256":identity.sha256}),
        });
    }
    let ids = tracks
        .iter()
        .map(|track| track.id.clone())
        .collect::<Vec<_>>();
    store
        .import(&ImportBundle {
            recording: Recording {
                id: recording.clone(),
                source_key,
                source_kind: if media { "youtube" } else { "meeting" }.into(),
                source_title: format!("Synthetic {mode}"),
                title_override: Some(format!("Saved {mode} title")),
                generated_title: None,
                created_at: THEN.into(),
                duration_ms: Some(1000),
                metadata: if media {
                    json!({})
                } else {
                    json!({"capture_mode":capture_mode})
                },
            },
            tracks,
            segments: vec![],
            original: json!({}),
            warnings: vec![],
        })
        .await
        .unwrap();
    let candidate = store
        .create_transcript_candidate(&CreateTranscriptCandidate {
            recording_id: recording.clone(),
            expected_revision: 0,
            track_ids: ids.clone(),
            model: "fixture".into(),
            model_revision: "1".into(),
        })
        .await
        .unwrap();
    for (ordinal, track) in ids.into_iter().enumerate() {
        let owner = CandidateRunOwner {
            candidate_id: candidate.id.clone(),
            track_id: track.clone(),
        };
        let request = RunProcessingInput {
            recording_id: recording.clone(),
            track_id: track.clone(),
            model: "fixture".into(),
            start_ms: 0,
            duration_ms: None,
            word_timestamps: false,
        };
        let run_id = parakeet_application::new_id();
        let mut run = store.start_candidate_run(
            &owner,
            &ProcessingRun {
                id: run_id.clone(),
                recording_id: recording.clone(),
                kind: "transcription".into(),
                model: "fixture".into(),
                model_revision: "1".into(),
                started_at: THEN.into(),
                completed_at: None,
                status: "running".into(),
                result: json!({}),
                error: None,
                configuration: json!({"request":request,"track":{"id":track},"ownership_protocol":OWNERSHIP_PROTOCOL,"control_protocol":CONTROL_PROTOCOL}),
            },
            None,
        ).await.unwrap();
        run.status = "completed".into();
        run.completed_at = Some(THEN.into());
        store
            .finish_candidate_run(
                &owner,
                &run,
                &[TranscriptSegment {
                    id: format!("{run_id}-0"),
                    recording_id: recording.clone(),
                    run_id,
                    track_id: Some(track),
                    ordinal: 0,
                    start_ms: Some(0),
                    end_ms: Some(999),
                    text: format!("{WORDS} {ordinal}"),
                    speaker_claim: None,
                    evidence: json!({}),
                }],
            )
            .await
            .unwrap();
    }
    if capture_mode == "dictation" {
        store
            .save_dictation(&DictationReceipt {
                id: format!("delivery-{recording}"),
                recording_id: recording.clone(),
                target: InsertionTarget {
                    bundle_id: "fixture.editor".into(),
                    process_id: 0,
                    element_token: "fixture".into(),
                },
                raw: WORDS.into(),
                enhanced: None,
                route: None,
                status: if failed {
                    "retained_after_failure"
                } else {
                    "inserted"
                }
                .into(),
                failure: failed.then(|| "Synthetic delivery failure".into()),
                created_at: THEN.into(),
                insertion: (!failed).then(|| InsertionReport {
                    method: "fixture".into(),
                    verification: "value_readback".into(),
                    clipboard_status: None,
                }),
                timings: Default::default(),
            })
            .await
            .unwrap();
    }
    AudioFixture { recording, files }
}

/// Simulate a process stopping immediately after its first durable move.
pub async fn stop_after_first_move(
    store: Arc<SqliteStore>,
    root: &Path,
    selection: &AudioReviewSelection,
) {
    let locking = Arc::new(LocalAudioRemovalLocking::new(
        root.into(),
        root.join("parakeet.db"),
    ));
    let worker = LockedAudioRemovalService::new(store.clone(), locking);
    let approval = ApprovedAudioRemoval {
        plan_id: selection.plan_id.clone(),
        reviewed_digest: selection.digest.clone(),
    };
    let at = chrono::Utc::now().timestamp_millis();
    worker
        .with_revalidated(approval, move |checked| async move {
            let intent = checked.record_intent(&*store, at).await.unwrap();
            let moved = intent
                .prepare_move(&*store, 0, at)
                .await
                .unwrap()
                .stage(store, at)
                .await
                .unwrap();
            assert!(moved.issue.is_none());
        })
        .await
        .unwrap();
}
