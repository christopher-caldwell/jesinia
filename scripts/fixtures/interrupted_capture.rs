// Shared synthetic pre-manifest evidence for desktop and CLI recovery tests.
use parakeet_application::{capture::CaptureSessionId, meeting::MeetingFinalization};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn seed(root: &Path) -> (CaptureSessionId, PathBuf) {
    let id = CaptureSessionId::parse(&parakeet_application::new_id()).unwrap();
    let directory = root.join("captures").join(id.as_str());
    fs::create_dir_all(&directory).unwrap();
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("capture.lock"))
        .unwrap();
    let plan = MeetingFinalization {
        version: 1,
        speaker_analysis: None,
        id: parakeet_application::new_id(),
        recording_id: String::new(),
        model: "fixture-unused".into(),
        model_revision: "pinned-revision".into(),
        status: "pending".into(),
        track_ids: vec![],
        completed: vec![],
        failures: vec![],
        dismissed_at: None,
        background_dispatch: true,
        attempts: 0,
        updated_at: "2026-12-28T11:00:00Z".into(),
    };
    fs::write(
        directory.join("session.json"),
        json!({
            "id": id, "title": "Interrupted fixture", "created_at": "2026-12-28T11:00:00Z",
            "microphone_uid": "fixture-mic", "system_audio": true, "dictation": false,
            "final_transcription": plan,
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        directory.join("controller-stop.json"),
        r#"{"stop_reason":"helper_failed"}"#,
    )
    .unwrap();

    // Half a second of mono PCM; the requested microphone file is missing.
    let mut bytes = b"caff\0\x01\0\0desc".to_vec();
    bytes.extend(32_i64.to_be_bytes());
    bytes.extend(16000_f64.to_be_bytes());
    bytes.extend(b"lpcm");
    for word in [2_u32, 2, 1, 1, 16] {
        bytes.extend(word.to_be_bytes());
    }
    bytes.extend(b"data");
    bytes.extend(16004_i64.to_be_bytes());
    bytes.resize(bytes.len() + 16004, 0);
    fs::write(directory.join("system-raw.caf"), bytes).unwrap();
    (id, directory)
}
