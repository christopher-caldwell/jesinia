//! Disposable libraries and local synthetic native capture evidence.
use async_trait::async_trait;
use jesinia_application::{
    capture::*,
    meeting::{MeetingFinalization, worker::MeetingDiscoveryQueries},
    processing::RunWrites,
    *,
};
use jesinia_database::{SqliteStore, create_empty, migrate, open_existing, open_read_only};
use jesinia_domain::{ImportBundle, ProcessingRun, TrackKind};
use jesinia_infrastructure::{
    cleanup::{GuardedAudioWrites, StorageGate},
    native::NativeBridge,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};
use tokio::sync::Semaphore;

struct Library {
    root: tempfile::TempDir,
    database: PathBuf,
    store: Arc<SqliteStore>,
}

impl Library {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("jesinia.db");
        create_empty(&database).await.unwrap();
        migrate(&database).await.unwrap();
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        Self {
            root,
            database,
            store,
        }
    }

    fn bridge(&self) -> Arc<NativeBridge> {
        Arc::new(NativeBridge::new(
            self.root.path().join("unused-helper"),
            self.root.path().into(),
        ))
    }

    fn guarded(&self) -> Arc<GuardedAudioWrites> {
        Arc::new(GuardedAudioWrites {
            gate: StorageGate::for_database(&self.database).unwrap(),
            library: self.store.clone(),
            locations: self.store.clone(),
        })
    }

    fn service(&self, writes: Arc<dyn LibraryWrites>) -> CaptureRecoveryService {
        CaptureRecoveryService::new(
            self.bridge(),
            self.store.clone(),
            self.store.clone(),
            writes,
        )
    }

    fn session(
        &self,
        dictation: bool,
        plan: Option<&MeetingFinalization>,
    ) -> (CaptureSessionId, PathBuf) {
        let id = CaptureSessionId::parse(&new_id()).unwrap();
        let path = self.root.path().join("captures").join(id.as_str());
        fs::create_dir_all(&path).unwrap();
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.path().join("capture.lock"))
            .unwrap();
        let uid = if dictation {
            "fixture-dictation"
        } else {
            "fixture-meeting"
        };
        write_json(
            &path,
            "session.json",
            json!({
                "id": id, "title": "Requested title", "created_at": "2026-12-28T11:00:00Z",
                "microphone_uid": uid, "system_audio": !dictation, "dictation": dictation,
                "backup_microphone_uid": if dictation { None } else { Some("fixture-backup") },
                "app_fallback_title": true, "final_transcription": plan,
            }),
        );
        (id, path)
    }
}

fn write_json(path: &Path, file: &str, value: Value) {
    fs::write(path.join(file), serde_json::to_vec(&value).unwrap()).unwrap();
}

fn audio(path: &Path, name: &str) {
    // Half a second of signed 16-bit mono silence in the CAF container.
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
    fs::write(path.join(name), bytes).unwrap();
}

fn originals(path: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(path)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().into_string().unwrap(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

fn plan() -> MeetingFinalization {
    MeetingFinalization {
        version: 1,
        speaker_analysis: None,
        id: new_id(),
        recording_id: String::new(),
        model: "fixture-local".into(),
        model_revision: "pinned-revision".into(),
        status: "pending".into(),
        track_ids: vec![],
        completed: vec![],
        failures: vec![],
        dismissed_at: None,
        background_dispatch: true,
        attempts: 0,
        updated_at: now(),
    }
}

async fn imported(service: &CaptureRecoveryService, id: &CaptureSessionId) -> ImportBundle {
    let RecoveredCapture::Imported { bundle } = service.recover(id).await.unwrap() else {
        panic!("expected a new import");
    };
    *bundle
}

#[tokio::test]
async fn pre_manifest_recovery_is_read_only_until_explicit_and_retains_partial_dictation() {
    let lib = Library::new().await;
    let service = lib.service(lib.guarded());
    let empty = service.discover().await.unwrap();
    assert!(!empty.capture_busy && empty.sessions.is_empty());
    assert!(!lib.root.path().join("capture.lock").exists());

    let (id, path) = lib.session(true, None);
    audio(&path, "microphone-raw.caf");
    fs::write(path.join("events.jsonl"), concat!(
        "{\"event\":\"first_buffer\",\"source\":\"microphone\",\"start_offset_ms\":0}\n",
        "{\"event\":\"capture_health\",\"source\":\"microphone\",\"code\":\"missing_timestamp\"}\n",
        "{\"event\":\"capture_finalizing\",\"stop_reason\":\"controller_disconnected\"}\n",
        "{\"event\":"
    )).unwrap();
    write_json(
        &path,
        "controller-stop.json",
        json!({"stop_reason": "helper_failed"}),
    );
    let original = originals(&path);
    let readonly = Arc::new(SqliteStore::new(
        open_read_only(&lib.database).await.unwrap(),
    ));
    let read_service =
        CaptureRecoveryService::new(lib.bridge(), readonly, lib.store.clone(), lib.guarded());
    let found = read_service.discover().await.unwrap();
    assert_eq!(found.sessions.len(), 1);
    let info = &found.sessions[0];
    assert_eq!(info.session_id, id);
    assert!(!info.has_manifest);
    assert_eq!(info.mode, CaptureMode::Dictation);
    assert_eq!(info.coverage, CaptureCoverage::Partial);
    assert_eq!(info.stop_reason, Some(CaptureStopReason::HelperFailed));
    assert_eq!(info.sources.len(), 1);
    assert_eq!(info.sources[0].kind, TrackKind::Microphone);
    assert_eq!(
        info.sources[0].retained_bytes,
        Some(original["microphone-raw.caf"].len() as u64)
    );
    assert_eq!(originals(&path), original);
    assert!(
        lib.store
            .detail(&id.recording_id())
            .await
            .unwrap()
            .is_none()
    );

    let pool = open_existing(&lib.database).await.unwrap();
    sqlx::query("CREATE TRIGGER abort_recovery BEFORE INSERT ON tracks BEGIN SELECT RAISE(ABORT, 'recovery rollback'); END")
        .execute(&pool).await.unwrap();
    let error = service.recover(&id).await.unwrap_err();
    assert_eq!(error.kind(), "persistence");
    assert!(error.to_string().contains("recovery rollback"));
    assert!(
        lib.store
            .detail(&id.recording_id())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(service.discover().await.unwrap().sessions.len(), 1);
    assert_eq!(originals(&path), original);
    sqlx::query("DROP TRIGGER abort_recovery")
        .execute(&pool)
        .await
        .unwrap();

    let bundle = imported(&service, &id).await;
    assert_eq!(bundle.recording.duration_ms, None);
    assert_eq!(bundle.recording.metadata["capture_mode"], "dictation");
    assert_eq!(bundle.recording.metadata["state"], "recovered_partial");
    assert_eq!(
        bundle.recording.metadata["capture"]["stop_reason"],
        "helper_failed"
    );
    assert_eq!(
        bundle.recording.metadata["capture"]["health_events"][0]["code"],
        "missing_timestamp"
    );
    assert_eq!(bundle.tracks[0].duration_ms, Some(500));
    assert_eq!(bundle.tracks[0].start_offset_ms, None);
    assert!(bundle.tracks[0].available && bundle.segments.is_empty());
    assert!(bundle.tracks[0].provenance["content_sha256"].is_string());
    assert!(bundle.original["manifest"].is_null());
    assert_eq!(originals(&path), original);
}

#[tokio::test]
async fn finalized_manifest_and_frozen_plan_survive_retry_restart_and_processing() {
    let lib = Library::new().await;
    let plan = plan();
    let (id, path) = lib.session(false, Some(&plan));
    audio(&path, "system-raw.caf");
    audio(&path, "microphone-raw.caf");
    // The header declares frames, but capture stopped before writing any packet.
    fs::OpenOptions::new()
        .write(true)
        .open(path.join("microphone-raw.caf"))
        .unwrap()
        .set_len(68)
        .unwrap();
    let manifest = json!({
        "schema":"com.parakeet.local.capture","schemaVersion":1,
        "meeting":{"id":id,"title":"Finalized title","createdAt":"2026-12-28T11:00:00Z","durationMs":2000},
        "evidence_marker":"original manifest",
    });
    let report = json!({
        "id":id,"errors":["microphone disconnected"],"stop_reason":"low_disk",
        "sourceAlignment":{
            "microphone":{"startOffsetMs":null,"terminal_code":"disconnected"},
            "system":{"startOffsetMs":321,"timelineFrameCount":8000,"sampleRate":16000}
        }
    });
    write_json(&path, "manifest.json", manifest.clone());
    write_json(&path, "meeting-recording-metadata.json", report.clone());
    let original = originals(&path);
    let service = lib.service(lib.guarded());

    let snapshot = service.discover().await.unwrap();
    assert_eq!(snapshot.sessions.len(), 1);
    assert!(snapshot.sessions[0].has_manifest && snapshot.sessions[0].has_frozen_plan);
    assert_eq!(snapshot.sessions[0].coverage, CaptureCoverage::Partial);
    assert_eq!(
        snapshot.sessions[0].sources[1].reported_offset_ms,
        Some(321)
    );

    let bundle = imported(&service, &id).await;
    assert_eq!(bundle.recording.source_title, "Finalized title");
    assert_eq!(bundle.recording.duration_ms, Some(2000));
    assert_eq!(bundle.original["manifest"], manifest);
    assert_eq!(bundle.original["metadata"], report);
    assert_eq!(
        bundle.recording.metadata["requested_final_transcription"],
        json!(plan)
    );
    let saved: MeetingFinalization =
        serde_json::from_value(bundle.recording.metadata["meeting_finalization"].clone()).unwrap();
    assert_eq!(saved.id, plan.id);
    assert_eq!(saved.model_revision, plan.model_revision);
    assert_eq!(saved.track_ids.len(), 2);
    assert!(!saved.background_dispatch);
    assert!(!bundle.tracks[0].available);
    assert!(
        bundle
            .warnings
            .iter()
            .any(|warning| warning.contains("no retained audio packet")),
        "{:?}",
        bundle.warnings
    );
    let detail = lib.store.detail(&id.recording_id()).await.unwrap().unwrap();
    assert_eq!(
        detail.recording.metadata["meeting_finalization"],
        json!(saved)
    );
    assert_eq!(bundle.tracks[0].start_offset_ms, None);
    assert_eq!(bundle.tracks[1].meeting_offset_ms(), Some(321));
    assert!(lib.store.unstarted_page(None).await.unwrap().is_empty());
    assert!(service.discover().await.unwrap().sessions.is_empty());

    let mut run = ProcessingRun {
        id: new_id(),
        recording_id: id.recording_id(),
        kind: "transcription".into(),
        model: saved.model,
        model_revision: saved.model_revision,
        status: "running".into(),
        started_at: now(),
        completed_at: None,
        configuration: json!({}),
        result: json!({}),
        error: None,
    };
    lib.store.start(&run).await.unwrap();
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&lib.database).await.unwrap(),
    ));
    let restarted = CaptureRecoveryService::new(
        lib.bridge(),
        reopened.clone(),
        reopened.clone(),
        lib.guarded(),
    );
    for status in ["running", "failed"] {
        if status == "failed" {
            run.status = "failed".into();
            run.completed_at = Some(now());
            run.error = Some("synthetic processing failure".into());
            reopened.finish(&run, &[]).await.unwrap();
        }
        assert!(restarted.discover().await.unwrap().sessions.is_empty());
        assert!(restarted.inspect(&id).await.unwrap().is_none());
        assert!(matches!(
            restarted.recover(&id).await.unwrap(),
            RecoveredCapture::AlreadyImported { recording_id } if recording_id == id.recording_id()
        ));
    }
    assert_eq!(originals(&path), original);
    assert_eq!(reopened.list(None).await.unwrap().len(), 1);
}

#[tokio::test]
async fn dismissal_survives_restart_and_cannot_restore_a_removed_capture() {
    let lib = Library::new().await;
    let (id, path) = lib.session(false, None);
    audio(&path, "system-raw.caf");
    let originals_before = originals(&path);
    let service = lib.service(lib.guarded());
    assert!(service.set_dismissed(&id, true).await.unwrap());
    assert!(!service.set_dismissed(&id, true).await.unwrap());

    let pool = open_existing(&lib.database).await.unwrap();
    let reopened = Arc::new(SqliteStore::new(pool.clone()));
    let restarted = CaptureRecoveryService::new(
        lib.bridge(),
        reopened.clone(),
        reopened.clone(),
        lib.guarded(),
    );
    assert!(restarted.discover().await.unwrap().sessions.is_empty());
    assert!(restarted.inspect(&id).await.unwrap().unwrap().dismissed);
    assert_eq!(
        restarted.discover_dismissed().await.unwrap().sessions[0].session_id,
        id
    );
    assert_eq!(
        restarted.recover(&id).await.unwrap_err().kind(),
        "session_dismissed"
    );
    assert!(restarted.set_dismissed(&id, false).await.unwrap());
    assert!(!restarted.set_dismissed(&id, false).await.unwrap());
    assert_eq!(restarted.discover().await.unwrap().sessions.len(), 1);
    assert!(
        restarted
            .discover_dismissed()
            .await
            .unwrap()
            .sessions
            .is_empty()
    );
    let bundle = imported(&restarted, &id).await;

    // Milestone 4's publication condition: retire the identity in the same
    // transaction that deletes its row, with the capture audio still present.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO capture_recovery_exclusions VALUES (?1, 'removed')")
        .bind(id.recording_id())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM recordings WHERE id = ?1")
        .bind(id.recording_id())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(restarted.discover().await.unwrap().sessions.is_empty());
    assert!(restarted.inspect(&id).await.unwrap().is_none());
    assert_eq!(
        restarted
            .set_dismissed(&id, false)
            .await
            .unwrap_err()
            .kind(),
        "session_removed"
    );
    assert_eq!(
        restarted.recover(&id).await.unwrap_err().kind(),
        "session_removed"
    );
    assert!(!reopened.import(&bundle).await.unwrap());
    assert_eq!(originals(&path), originals_before);
}

struct PausedImport {
    entered: Semaphore,
    resume: Semaphore,
    delegate: Arc<dyn LibraryWrites>,
}

impl PausedImport {
    fn new(delegate: Arc<dyn LibraryWrites>) -> Self {
        Self {
            entered: Semaphore::new(0),
            resume: Semaphore::new(0),
            delegate,
        }
    }
}

#[async_trait]
impl LibraryWrites for PausedImport {
    async fn import(&self, bundle: &ImportBundle) -> Result<bool, PersistenceError> {
        self.entered.add_permits(1);
        self.resume.acquire().await.unwrap().forget();
        self.delegate.import(bundle).await
    }
    async fn rename(&self, id: &str, title: &str) -> Result<bool, PersistenceError> {
        self.delegate.rename(id, title).await
    }
}

#[tokio::test]
async fn ownership_covers_both_save_and_recovery_through_commit() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::time::{Duration, timeout};

    let lib = Library::new().await;
    let paused = Arc::new(PausedImport::new(lib.guarded()));
    let helper = lib.root.path().join("fixture-helper");
    fs::write(
        &helper,
        include_str!("../../../scripts/fixtures/meeting-capture.sh"),
    )
    .unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let native = Arc::new(NativeBridge::new(helper, lib.root.path().into()));
    let capture = CaptureService::new(native, paused.clone());
    let write = tokio::spawn(async move {
        capture
            .record(
                CaptureRecordingInput {
                    microphone_uid: None,
                    backup_microphone_uid: None,
                    system_audio: true,
                    title: "Save race".into(),
                    duration: CaptureDuration::Timed { maximum_seconds: 1 },
                    final_transcription: None,
                    release: None,
                    app_fallback_title: false,
                },
                Arc::new(AtomicBool::new(true)),
            )
            .await
            .unwrap()
    });
    timeout(Duration::from_secs(10), paused.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let dir = fs::read_dir(lib.root.path().join("captures"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let id = CaptureSessionId::parse(dir.file_name().unwrap().to_str().unwrap()).unwrap();
    let service = lib.service(lib.guarded());
    assert!(service.discover().await.unwrap().capture_busy);
    assert_eq!(
        service.recover(&id).await.unwrap_err().kind(),
        "capture_active"
    );
    assert_eq!(
        service.set_dismissed(&id, true).await.unwrap_err().kind(),
        "capture_active"
    );
    paused.resume.add_permits(1);
    assert_eq!(write.await.unwrap().recording.id, id.recording_id());
    assert!(matches!(
        service.recover(&id).await.unwrap(),
        RecoveredCapture::AlreadyImported { .. }
    ));

    let (id, path) = lib.session(false, None);
    audio(&path, "system-raw.caf");
    let paused = Arc::new(PausedImport::new(lib.guarded()));
    let first = lib.service(paused.clone());
    let target = id.clone();
    let write = tokio::spawn(async move { first.recover(&target).await.unwrap() });
    timeout(Duration::from_secs(10), paused.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    assert!(service.discover().await.unwrap().capture_busy);
    assert_eq!(
        service.recover(&id).await.unwrap_err().kind(),
        "capture_active"
    );
    write.abort();
    assert!(write.await.unwrap_err().is_cancelled());
    assert!(service.discover().await.unwrap().capture_busy);
    paused.resume.add_permits(1);
    timeout(Duration::from_secs(10), async {
        loop {
            match service.recover(&id).await {
                Ok(RecoveredCapture::AlreadyImported { .. }) => break,
                Err(error) if error.kind() == "capture_active" => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                outcome => panic!("unexpected recovery outcome: {outcome:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(lib.store.list(None).await.unwrap().len(), 2);
}

#[tokio::test]
async fn unsafe_or_mismatched_entries_do_not_hide_a_trusted_session() {
    use std::os::unix::fs::symlink;
    let lib = Library::new().await;
    let (valid, path) = lib.session(false, None);
    audio(&path, "system-raw.caf");
    let before = originals(&path);
    let external = tempfile::tempdir().unwrap();
    audio(external.path(), "system-raw.caf");
    let external_before = originals(external.path());
    let (linked, path_linked) = lib.session(false, None);
    symlink(
        external.path().join("system-raw.caf"),
        path_linked.join("system-raw.caf"),
    )
    .unwrap();
    let (hardlinked, path_hardlinked) = lib.session(false, None);
    fs::hard_link(
        external.path().join("system-raw.caf"),
        path_hardlinked.join("system-raw.caf"),
    )
    .unwrap();
    let (wrong_id, path_wrong) = lib.session(false, None);
    audio(&path_wrong, "system-raw.caf");
    write_json(
        &path_wrong,
        "manifest.json",
        json!({
            "schema":"com.parakeet.local.capture","schemaVersion":1,"meeting":{"id":valid}
        }),
    );
    let symlink_id = CaptureSessionId::parse(&new_id()).unwrap();
    let alias = lib.root.path().join("captures").join(symlink_id.as_str());
    symlink(&path, &alias).unwrap();
    let service = lib.service(lib.guarded());
    let snapshot = service.discover().await.unwrap();
    assert_eq!(snapshot.sessions.len(), 1);
    assert_eq!(snapshot.sessions[0].session_id, valid);
    for id in [linked, hardlinked, wrong_id, symlink_id] {
        assert_eq!(
            service.recover(&id).await.unwrap_err().kind(),
            "session_not_found"
        );
    }
    assert!(service.recover_directory(&alias).await.is_err());
    assert!(service.recover_directory(external.path()).await.is_err());
    assert_eq!(originals(&path), before);
    assert_eq!(originals(external.path()), external_before);
}

#[tokio::test]
async fn recovery_keeps_backup_microphone_provenance() {
    let lib = Library::new().await;
    let service = lib.service(lib.guarded());
    let (id, path) = lib.session(false, None);
    audio(&path, "microphone-raw.caf");
    fs::write(path.join("events.jsonl"), concat!(
        "{\"event\":\"capture_health\",\"source\":\"microphone\",\"code\":\"backup_microphone\",\"backup_microphone_uid\":\"fixture-backup\",\"primary_code\":\"stalled\"}\n",
        "{\"event\":\"first_buffer\",\"source\":\"microphone\",\"start_offset_ms\":12400}\n",
    ))
    .unwrap();

    let bundle = imported(&service, &id).await;
    let capture = &bundle.recording.metadata["capture"];
    assert_eq!(capture["requestedMicrophoneUID"], "fixture-meeting");
    assert_eq!(capture["backupMicrophoneUID"], "fixture-backup");
    assert_eq!(capture["health_events"][0]["primary_code"], "stalled");
    assert_eq!(bundle.tracks[0].start_offset_ms, Some(12400));
}

#[tokio::test]
async fn recovery_keeps_only_the_input_the_helper_last_bound() {
    let started = |event: &str, device: Option<&str>| {
        json!({
            "event": event,
            "effective_microphone_uid": device.map(|name| format!("uid-{name}")),
            "effective_microphone_name": device,
        })
        .to_string()
    };
    let primary = started("capture_started", Some("Synthetic primary"));
    let switching = started("microphone_switching", None);
    let backup = started("microphone_started", Some("Synthetic backup"));
    for (events, expected) in [
        (vec![&primary], json!("Synthetic primary")),
        (
            vec![&primary, &switching, &backup],
            json!("Synthetic backup"),
        ),
        (vec![&primary, &switching], Value::Null),
        (vec![], Value::Null),
    ] {
        let lib = Library::new().await;
        let service = lib.service(lib.guarded());
        let (id, path) = lib.session(false, None);
        audio(&path, "microphone-raw.caf");
        let log: String = events.iter().map(|line| format!("{line}\n")).collect();
        fs::write(path.join("events.jsonl"), log).unwrap();
        let bundle = imported(&service, &id).await;
        assert_eq!(
            bundle.recording.metadata["capture"]["effectiveMicrophoneName"],
            expected
        );
    }
}

#[tokio::test]
async fn recovery_respects_the_reported_input_when_filling_in_its_name() {
    let log = "{\"event\":\"microphone_started\",\"effective_microphone_uid\":\"backup\",\"effective_microphone_name\":\"Synthetic backup\"}\n";
    for (report, expected_uid, expected_name) in [
        (
            json!({"effectiveMicrophoneUID": "primary"}),
            json!("primary"),
            Value::Null,
        ),
        (
            json!({"effectiveMicrophoneUID": "backup"}),
            json!("backup"),
            json!("Synthetic backup"),
        ),
        (
            json!({"effectiveMicrophoneUID": null, "effectiveMicrophoneName": null}),
            Value::Null,
            Value::Null,
        ),
        (
            json!({"effectiveMicrophoneUID": "primary", "effectiveMicrophoneName": "Synthetic primary"}),
            json!("primary"),
            json!("Synthetic primary"),
        ),
    ] {
        let lib = Library::new().await;
        let service = lib.service(lib.guarded());
        let (id, path) = lib.session(false, None);
        audio(&path, "microphone-raw.caf");
        write_json(&path, "meeting-recording-metadata.json", report);
        fs::write(path.join("events.jsonl"), log).unwrap();
        let bundle = imported(&service, &id).await;
        let capture = &bundle.recording.metadata["capture"];
        assert_eq!(capture["effectiveMicrophoneUID"], expected_uid);
        assert_eq!(capture["effectiveMicrophoneName"], expected_name);
    }
}
