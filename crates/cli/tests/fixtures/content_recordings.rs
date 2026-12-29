use parakeet_application::{
    LibraryWrites, audio_locations::AudioFileIdentityReader, capture::CaptureSessionId,
    jobs::OWNERSHIP_PROTOCOL, processing::RunProcessingInput, processing_control::CONTROL_PROTOCOL,
    speakers::SpeakerWrites, transcripts::*,
};
use parakeet_database::SqliteStore;
use parakeet_domain::{
    AudioTrack, ImportBundle, ProcessingRun, Recording, SpeakerProfile, TrackKind,
    TranscriptSegment, VoiceExample, storage::content::*,
};
use parakeet_infrastructure::audio::LocalAudioIdentity;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

const THEN: &str = "2026-01-01T00:00:00Z";
pub(crate) const PRIVATE_TEXT: &str = "Synthetic private fixture 🌳";

pub(crate) struct Seed {
    pub(crate) id: String,
    pub(crate) path: PathBuf,
    track: String,
}

pub(crate) fn policy() -> ContentRetentionPolicy {
    ContentRetentionPolicy {
        defaults: ContentRetentionDefaults {
            audio: AudioRetentionRule::AfterSuccessfulOutcome,
            transcript: TranscriptRetentionRule::AfterAge {
                days: 1.try_into().unwrap(),
            },
        },
        ..Default::default()
    }
}

pub(crate) async fn seed(
    store: &SqliteStore,
    root: &Path,
    session: &str,
    alias: Option<&Path>,
) -> Seed {
    let session = CaptureSessionId::parse(session).unwrap();
    let id = session.recording_id();
    let track = format!("track-{id}");
    let path = root.join(format!("captures/{}/microphone-raw.caf", session.as_str()));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    if let Some(alias) = alias {
        symlink(alias, &path).unwrap();
    } else {
        fs::write(&path, b"synthetic owned audio fixture").unwrap();
    }
    let fingerprint = LocalAudioIdentity.identify(&path).await.unwrap();
    store.import(&ImportBundle {
        recording: Recording {
            id: id.clone(), source_key: session.source_key(), source_kind: "meeting".into(),
            source_title: PRIVATE_TEXT.into(), title_override: None, generated_title: None,
            created_at: THEN.into(), duration_ms: Some(1000), metadata: json!({"capture_mode":"meeting"}),
        },
        tracks: vec![AudioTrack {
            id: track.clone(), recording_id: id.clone(), kind: TrackKind::Microphone,
            path: path.to_str().unwrap().into(), start_offset_ms: Some(0),
            sample_rate: Some(16000), duration_ms: Some(1000), available: true,
            size_bytes: Some(fingerprint.size_bytes), modified_unix_ms: Some(fingerprint.modified_unix_ms),
            provenance: json!({"ownership":"application_owned","content_sha256":fingerprint.sha256}),
        }],
        segments: vec![], original: json!({"transcript":null}), warnings: vec![],
    }).await.unwrap();
    let candidate = store
        .create_transcript_candidate(&CreateTranscriptCandidate {
            recording_id: id.clone(),
            expected_revision: 0,
            track_ids: vec![track.clone()],
            model: "fixture".into(),
            model_revision: "1".into(),
        })
        .await
        .unwrap();
    let owner = CandidateRunOwner {
        candidate_id: candidate.id,
        track_id: track.clone(),
    };
    let request = RunProcessingInput {
        recording_id: id.clone(),
        track_id: track.clone(),
        model: "fixture".into(),
        start_ms: 0,
        duration_ms: None,
        word_timestamps: false,
    };
    let run_id = parakeet_application::new_id();
    let mut run = store
        .start_candidate_run(
            &owner,
            &ProcessingRun {
                id: run_id.clone(),
                recording_id: id.clone(),
                kind: "transcription".into(),
                model: "fixture".into(),
                model_revision: "1".into(),
                started_at: THEN.into(),
                completed_at: None,
                status: "running".into(),
                result: json!({}),
                error: None,
                configuration: json!({"request":request,"track":{"id":track},
            "ownership_protocol":OWNERSHIP_PROTOCOL,"control_protocol":CONTROL_PROTOCOL}),
            },
            None,
        )
        .await
        .unwrap();
    run.status = "completed".into();
    run.completed_at = Some(THEN.into());
    let segment = TranscriptSegment {
        id: format!("{run_id}-text"),
        recording_id: id.clone(),
        run_id,
        track_id: Some(track.clone()),
        ordinal: 0,
        start_ms: Some(0),
        end_ms: Some(999),
        text: PRIVATE_TEXT.into(),
        speaker_claim: None,
        evidence: json!({}),
    };
    assert!(matches!(
        store
            .finish_candidate_run(&owner, &run, &[segment])
            .await
            .unwrap(),
        CandidateSettlement::Initialized { .. }
    ));
    Seed { id, track, path }
}

pub(crate) async fn enroll(store: &SqliteStore, seed: &Seed) {
    store
        .create_profile(&SpeakerProfile {
            id: "fixture-profile".into(),
            name: PRIVATE_TEXT.into(),
            created_at: THEN.into(),
        })
        .await
        .unwrap();
    store
        .enroll(&VoiceExample {
            id: "fixture-voice".into(),
            profile_id: "fixture-profile".into(),
            recording_id: seed.id.clone(),
            track_id: seed.track.clone(),
            start_ms: 0,
            end_ms: 3000,
            model: "fixture".into(),
            revision: "1".into(),
            capture_domain: "microphone".into(),
            vector: vec![1.],
            verified_at: THEN.into(),
        })
        .await
        .unwrap();
}
