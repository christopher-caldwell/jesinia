//! Synthetic local fixtures. The test output helper consumes PCM without a device.
use parakeet_application::capture::CaptureSessionId;
use serde_json::json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub fn tone(path: &Path, rate: u32, duration_ms: u32, frequency: f64) {
    let frames = rate * duration_ms / 1000;
    let data_len = frames * 2;
    let mut pcm = Vec::with_capacity(data_len as usize + 44);
    pcm.extend(b"RIFF");
    pcm.extend((36 + data_len).to_le_bytes());
    pcm.extend(b"WAVEfmt ");
    pcm.extend(16u32.to_le_bytes());
    pcm.extend(1u16.to_le_bytes());
    pcm.extend(1u16.to_le_bytes());
    pcm.extend(rate.to_le_bytes());
    pcm.extend((rate * 2).to_le_bytes());
    pcm.extend(2u16.to_le_bytes());
    pcm.extend(16u16.to_le_bytes());
    pcm.extend(b"data");
    pcm.extend(data_len.to_le_bytes());
    for frame in 0..frames {
        let phase = f64::from(frame) * std::f64::consts::TAU * frequency / f64::from(rate);
        pcm.extend(((phase.sin() * 8192.).round() as i16).to_le_bytes());
    }
    fs::write(path, pcm).unwrap();
}

pub fn legacy_db(root: &Path) -> PathBuf {
    fs::create_dir_all(root).unwrap();
    tone(&root.join("legacy.wav"), 16_000, 2400, 440.);
    let database = root.join("foreign.sqlite");
    let rows = json!([
        ["text-id-is-16xxx", "legacy.wav", [
            {"id":"first","text":"Read-only imported words","speakerLabel":"Original label","startMs":100,"endMs":650},
            {"id":"invalid","text":"Untimed imported words","speakerLabel":"Uncertain label","startMs":800,"endMs":700}
        ]],
        ["missing-recording", "missing.wav", [
            {"id":"missing","text":"Text survives missing audio","startMs":null,"endMs":null}
        ]],
    ]);
    let status = std::process::Command::new("python3").arg("-c").arg(r#"
import json, sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    db.execute("CREATE TABLE transcriptions(id BLOB PRIMARY KEY,fileName TEXT,createdAt TEXT,sourceType TEXT,filePath TEXT,durationMs INTEGER,transcriptSegments TEXT)")
    for key, file, rows in json.loads(sys.argv[2]):
        db.execute("INSERT INTO transcriptions VALUES(?1,?1,'2026-01-01T00:00:00Z','meeting',?2,2400,?3)", (key, file, json.dumps(rows)))
"#).arg(&database).arg(rows.to_string()).status().unwrap();
    assert!(status.success());
    database
}

pub struct NativeFixture {
    pub directory: PathBuf,
    pub recording: String,
}

pub fn native_folder(
    root: &Path,
    mic_ms: u32,
    system_offset: u32,
    system_ms: u32,
    turns: usize,
) -> NativeFixture {
    let session = CaptureSessionId::parse(&parakeet_application::new_id()).unwrap();
    let directory = root.join("captures").join(session.as_str());
    fs::create_dir_all(&directory).unwrap();
    // FFprobe sniffs the PCM container. The native naming and alignment
    // metadata exercise the same artifact path without a recorder.
    tone(&directory.join("microphone-raw.caf"), 16_000, mic_ms, 440.);
    tone(&directory.join("system-raw.caf"), 24_000, system_ms, 880.);
    fs::write(directory.join("manifest.json"), json!({
        "schema": "com.parakeet.local.capture", "schemaVersion": 1,
        "meeting":{"id":session.as_str(),"title":"Synthetic conversation","createdAt":"2026-01-01T00:00:00Z",
            "durationMs":mic_ms.saturating_add(100).max(system_offset + system_ms)}
    }).to_string()).unwrap();
    fs::write(directory.join("meeting-recording-metadata.json"), json!({
        "requestedMicrophoneUID": "fixture", "requestedSystemAudio":true,
        "sourceAlignment": {
            "microphone":{"startOffsetMs":100,"timelineFrameCount":mic_ms * 16,"sampleRate":16000},
            "system":{"startOffsetMs":system_offset,"timelineFrameCount":system_ms * 24,"sampleRate":24000}
        }
    }).to_string()).unwrap();
    let rows = (0..turns)
        .map(|i| {
            json!({
                "id":format!("turn-{i}"),"text":format!("Conversation turn {i}"),
                "startMs":i * 100,"endMs":i * 100 + 98
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        directory.join("transcript.json"),
        json!({"transcriptSegments":rows}).to_string(),
    )
    .unwrap();
    NativeFixture {
        directory,
        recording: session.recording_id(),
    }
}

pub fn sink(root: &Path) -> PathBuf {
    let path = root.join("offline-audio-sink");
    fs::write(
        &path,
        r#"#!/usr/bin/env python3
import pathlib, sys, time
base = pathlib.Path(sys.argv[0]).parent
command = sys.argv[1]
if command == 'devices':
    print('{"devices":[]}')
    raise SystemExit(0)
if command != 'play-pcm':
    raise SystemExit(2)
gate = base / 'playback-gate'
observed = 0
with (base / 'heard.pcm').open('wb') as output:
    while True:
        if gate.exists():
            while observed >= int(gate.read_text()):
                time.sleep(0.01)
        block = sys.stdin.buffer.read(2048 * 4)
        if not block:
            break
        output.write(block)
        observed += len(block) // 4
        print(observed, flush=True)
"#,
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

pub async fn load_native(store: &parakeet_database::SqliteStore, fixture: &NativeFixture) -> bool {
    use parakeet_application::{LibraryWrites, RecordingSource};
    let result = parakeet_infrastructure::artifacts::MacParakeetArtifacts
        .discover(&fixture.directory)
        .await
        .unwrap();
    let [recording] = result.recordings.as_slice() else {
        panic!("fixture should normalize as one native meeting")
    };
    assert_eq!(recording.recording.id, fixture.recording);
    store.import(recording).await.unwrap()
}
