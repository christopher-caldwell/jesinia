use super::*;
use parakeet_application::storage::content::{
    capture_inventory::*,
    inventory::{ContentInventoryScope, UninspectedContentEvidence},
};
use parakeet_infrastructure::native::LocalCaptureSourceInspection;

async fn service(library: &Library) -> CaptureSourceInventoryService<SqliteStore> {
    let store = Arc::new(SqliteStore::new(
        open_read_only(&library.database).await.unwrap(),
    ));
    CaptureSourceInventoryService::new(
        store,
        Arc::new(LocalCaptureSourceInspection::new(library.root.clone())),
    )
}

fn names(dir: &Path) -> Vec<std::ffi::OsString> {
    let mut list: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    list.sort_unstable();
    list
}

pub(super) fn captured_sidecars(library: &Library, seed: &Seed, session: &str) {
    let path = seed.path.parent().unwrap();
    fs::write(library.root.join("capture.lock"), b"").unwrap();
    for (name, value) in [
        (
            "session.json",
            json!({
                "id":session, "title":"fixture-private-title", "created_at":THEN,
                "microphone_uid":"fixture-device", "system_audio":false,"dictation":false,
                "final_transcription":{"model":"fixture-private-model"}
            }),
        ),
        (
            "manifest.json",
            json!({"schema":"com.parakeet.local.capture","schemaVersion":1,
            "meeting":{"id":session,"title":"fixture-private-title"}}),
        ),
        (
            "meeting-recording-metadata.json",
            json!({"id":session,
            "sourceAlignment":{"microphone":{"startOffsetMs":0,"writtenFrameCount":16000}}}),
        ),
        (
            "controller-stop.json",
            json!({"id":session,"stop_reason":"user_stopped"}),
        ),
        (
            "transcript.json",
            json!({"rawTranscript":"fixture-private-text"}),
        ),
    ] {
        fs::write(path.join(name), serde_json::to_vec(&value).unwrap()).unwrap();
    }
    fs::write(
        path.join("events.jsonl"),
        b"{\"event\":\"first_buffer\",\"message\":\"fixture-private-event\"}\n",
    )
    .unwrap();
}

fn artifact(
    capture: &CaptureFilesystemEvidence,
    kind: CaptureArtifactKind,
) -> &CaptureArtifactObservation {
    capture
        .artifacts
        .iter()
        .find(|file| file.kind == kind)
        .unwrap()
}

#[tokio::test]
async fn owned_capture_recovery_and_transcript_sidecars_are_private_and_scoped() {
    use CaptureArtifactKind::*;
    use CaptureArtifactState::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    fs::write(
        other.path.parent().unwrap().join("session.json"),
        b"foreign unreadable fixture",
    )
    .unwrap();
    sqlx::query(
        "UPDATE recordings SET metadata = json_set(metadata,'$.source_id',?2,'$.source_folder',?3,
        '$.state','recovered_partial') WHERE id = ?1",
    )
    .bind(&seed.id)
    .bind(A)
    .bind(seed.path.parent().unwrap().to_str().unwrap())
    .execute(&library.pool)
    .await
    .unwrap();

    let directory = seed.path.parent().unwrap();
    let before = names(directory);
    let revision = library
        .store
        .current_content_audio_revision()
        .await
        .unwrap();
    let inventory = service(&library).await;
    let result = inventory
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    assert_eq!(result.capture.status, CaptureInventoryStatus::Observed);
    assert!(result.capture.recovery_inputs_observed && result.capture.transcript_sidecar_observed);
    assert!(result.capture.frozen_transcription_request_observed);
    assert!(result.database.snapshot.recording.partial_capture_recorded);
    for role in [Request, Manifest, Report, Controller, Transcript, Events] {
        assert_eq!(artifact(&result.capture, role).state, Observed, "{role:?}");
    }
    assert_eq!(
        artifact(&result.capture, MicrophoneAudio).state,
        VerifiedSource
    );
    assert_eq!(
        artifact(&result.capture, MicrophoneAudio).review,
        CaptureArtifactReview::PreserveSourceAudio
    );
    assert_eq!(artifact(&result.capture, SystemAudio).state, Absent);
    assert_eq!(
        artifact(&result.capture, Transcript).review,
        CaptureArtifactReview::ReviewTranscriptCopy
    );
    assert!(result.capture.reference_walk_complete_within_root);
    assert!(!result.capture.unreconciled_source_locators);
    let encoded = serde_json::to_string(&result).unwrap();
    for marker in [
        "fixture-private",
        "microphone-raw",
        A,
        B,
        library.root.to_str().unwrap(),
    ] {
        assert!(!encoded.contains(marker), "unexpected private field");
    }
    assert!(
        result
            .database
            .unresolved
            .contains(&UninspectedContentEvidence::RunScratchAndResumableChunks)
    );
    assert!(
        result
            .database
            .unresolved
            .contains(&UninspectedContentEvidence::CleanupReviewAndRecoveryPayloads)
    );

    let whole = inventory
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(
        artifact(&whole.capture, MicrophoneAudio).review,
        CaptureArtifactReview::ReviewSourceOwnership
    );
    assert_eq!(before, names(directory));
    assert_eq!(fs::read(library.root.join("capture.lock")).unwrap(), b"");
    assert_eq!(
        library
            .store
            .current_content_audio_revision()
            .await
            .unwrap(),
        revision
    );
}

#[tokio::test]
async fn external_sources_and_unbound_native_hints_are_never_opened() {
    use CaptureInventoryStatus::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    // There is a plausible session directory, but no marker. External
    // classification returns without even attempting native access.
    for (source_key, kind, metadata) in [
        (
            "macparakeet:meeting:private-import",
            "meeting",
            json!({"origin":"macparakeet_database_read_only"}),
        ),
        (
            "external:file:private-import",
            "file",
            json!({"path":seed.path}),
        ),
        (
            "macparakeet:artifact:private-import",
            "meeting",
            json!({"source_folder":seed.path.parent().unwrap()}),
        ),
    ] {
        sqlx::query("UPDATE recordings SET source_key=?2,source_kind=?3,metadata=?4 WHERE id=?1")
            .bind(&seed.id)
            .bind(source_key)
            .bind(kind)
            .bind(metadata.to_string())
            .execute(&library.pool)
            .await
            .unwrap();
        let view = service(&library)
            .await
            .inspect(&seed.id, ContentInventoryScope::WholeRecording)
            .await
            .unwrap();
        assert_eq!(view.capture.status, External);
        assert!(view.capture.artifacts.is_empty());
        assert!(
            !serde_json::to_string(&view)
                .unwrap()
                .contains("private-import")
        );
    }
    for (key, metadata) in [
        (format!("parakeet:capture:{B}"), json!({})),
        (
            format!("parakeet:capture:{A}"),
            json!({"source_folder":library.root.join("other")}),
        ),
    ] {
        sqlx::query(
            "UPDATE recordings SET source_key=?2,source_kind='meeting',metadata=?3 WHERE id=?1",
        )
        .bind(&seed.id)
        .bind(key)
        .bind(metadata.to_string())
        .execute(&library.pool)
        .await
        .unwrap();
        let view = service(&library)
            .await
            .inspect(&seed.id, ContentInventoryScope::WholeRecording)
            .await
            .unwrap();
        assert_eq!(view.capture.status, Conflicting);
        assert!(view.capture.artifacts.is_empty());
    }
    assert!(!library.root.join("capture.lock").exists());
}

#[tokio::test]
async fn missing_marker_missing_session_and_busy_capture_are_distinct() {
    use CaptureInventoryStatus::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let inventory = service(&library).await;
    assert_eq!(
        inventory
            .inspect(&seed.id, ContentInventoryScope::WholeRecording)
            .await
            .unwrap()
            .capture
            .status,
        Uncertain
    );
    assert!(!library.root.join("capture.lock").exists());
    captured_sidecars(&library, &seed, A);
    use parakeet_application::capture::CaptureRecoveryFiles;
    let bridge = parakeet_infrastructure::native::NativeBridge::new(
        library.root.join("unused-fixture-executable"),
        library.root.clone(),
    );
    let marker = bridge.exclusive_access().await.unwrap().unwrap();
    assert_eq!(
        inventory
            .inspect(&seed.id, ContentInventoryScope::WholeRecording)
            .await
            .unwrap()
            .capture
            .status,
        Busy
    );
    drop(marker);
    fs::rename(
        seed.path.parent().unwrap(),
        library.root.join("parked-fixture-capture"),
    )
    .unwrap();
    let absent = inventory
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(absent.capture.status, Absent);
    assert!(absent.capture.unreconciled_source_locators);
}

#[tokio::test]
async fn indexed_reference_walk_finds_late_alias_without_following_it() {
    let library = Library::new().await;
    let selected = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    captured_sidecars(&library, &selected, A);
    let alias = library.root.join("other-track-link");
    symlink(&selected.path, &alias).unwrap();
    let mut tx = library.pool.begin().await.unwrap();
    for ordinal in 0..AUDIO_REFERENCE_BATCH_SIZE {
        sqlx::query(
            "INSERT INTO tracks(id,recording_id,data) VALUES (?1,?2,json_object('path',?3))",
        )
        .bind(format!("earlier-{ordinal:04}"))
        .bind(&other.id)
        .bind(other.path.to_str().unwrap())
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO tracks(id,recording_id,data) VALUES ('zz-alias',?1,json_object('path',?2))",
    )
    .bind(&other.id)
    .bind(alias.to_str().unwrap())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let view = service(&library)
        .await
        .inspect(&selected.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(
        artifact(&view.capture, CaptureArtifactKind::MicrophoneAudio).state,
        CaptureArtifactState::Shared
    );
    assert!(view.capture.unreconciled_source_locators);
    assert!(view.capture.reference_walk_complete_within_root);
    assert!(fs::symlink_metadata(alias).unwrap().is_symlink());

    let external = tempfile::tempdir().unwrap();
    let target = external.path().join("opaque-fixture");
    fs::write(&target, b"synthetic external evidence").unwrap();
    let local = selected.path.parent().unwrap().join("system-raw.caf");
    symlink(&target, &local).unwrap();
    fs::hard_link(&selected.path, library.root.join("extra-link")).unwrap();
    let view = service(&library)
        .await
        .inspect(&selected.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(
        artifact(&view.capture, CaptureArtifactKind::MicrophoneAudio).state,
        CaptureArtifactState::HardLinked
    );
    assert_eq!(
        artifact(&view.capture, CaptureArtifactKind::SystemAudio).state,
        CaptureArtifactState::Alias
    );
    assert_eq!(fs::read(&target).unwrap(), b"synthetic external evidence");
}

#[tokio::test]
async fn malformed_conflicting_and_large_capture_artifacts_are_diagnostic() {
    use CaptureArtifactKind::*;
    use CaptureArtifactState::*;
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    let dir = seed.path.parent().unwrap();
    fs::write(dir.join("session.json"), b"{").unwrap();
    fs::write(
        dir.join("manifest.json"),
        json!({"schema":"com.parakeet.local.capture","schemaVersion":1,"meeting":{"id":B}})
            .to_string(),
    )
    .unwrap();
    fs::write(dir.join("events.jsonl"), b"malformed line\n").unwrap();
    fs::File::create(dir.join("transcript.json"))
        .unwrap()
        .set_len(1_048_577)
        .unwrap();
    fs::File::create(dir.join("system-raw.caf"))
        .unwrap()
        .set_len(40 * 1024 * 1024)
        .unwrap();
    sqlx::query(
        "INSERT INTO tracks(id,recording_id,data) VALUES ('system-fixture',?1,json_object(
        'path',?2,'kind','system','available',json('true'),'size_bytes',?3,'modified_unix_ms',?4,
        'provenance',json_object('ownership','application_owned','content_sha256',?5)))",
    )
    .bind(&seed.id)
    .bind(dir.join("system-raw.caf").to_str().unwrap())
    .bind(40 * 1024 * 1024_i64)
    .bind({
        let m = fs::metadata(dir.join("system-raw.caf")).unwrap();
        m.mtime() * 1000 + m.mtime_nsec() / 1_000_000
    })
    .bind("0".repeat(64))
    .execute(&library.pool)
    .await
    .unwrap();
    let original = fs::metadata(&seed.path).unwrap();
    fs::write(&seed.path, vec![b'x'; original.len() as usize]).unwrap();
    fs::File::open(&seed.path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(original.modified().unwrap()))
        .unwrap();
    for n in 0..70 {
        fs::write(
            dir.join(format!("unknown-fixture-{n:02}")),
            b"private fixture",
        )
        .unwrap();
    }
    let view = service(&library)
        .await
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(view.capture.status, CaptureInventoryStatus::Conflicting);
    assert_eq!(artifact(&view.capture, Request).state, Malformed);
    assert_eq!(artifact(&view.capture, Manifest).state, Conflicting);
    assert_eq!(artifact(&view.capture, Events).state, Malformed);
    assert_eq!(artifact(&view.capture, Transcript).state, ReadLimit);
    assert_eq!(artifact(&view.capture, MicrophoneAudio).state, Changed);
    assert_eq!(artifact(&view.capture, SystemAudio).state, ReadLimit);
    assert!(view.capture.directory_limit_reached && view.capture.unattributed_entries);
    assert!(!view.capture.recovery_inputs_observed);
}

struct ChangingAdapter {
    adapter: LocalCaptureSourceInspection,
    path: PathBuf,
}

struct ChangingScan {
    scan: Box<dyn CaptureSourceScan>,
    path: PathBuf,
}

#[async_trait::async_trait]
impl CaptureSourceInspection for ChangingAdapter {
    async fn start_capture_source_inventory(
        &self,
        target: CaptureSourceTarget,
    ) -> Result<CaptureSourceInspectionStart, CapabilityError> {
        match self.adapter.start_capture_source_inventory(target).await? {
            CaptureSourceInspectionStart::Scan(scan) => {
                Ok(CaptureSourceInspectionStart::Scan(Box::new(ChangingScan {
                    scan,
                    path: self.path.clone(),
                })))
            }
            finished => Ok(finished),
        }
    }
}

#[async_trait::async_trait]
impl CaptureSourceScan for ChangingScan {
    async fn observe_references(
        self: Box<Self>,
        references: Vec<ContentAudioReference>,
    ) -> Result<Box<dyn CaptureSourceScan>, CapabilityError> {
        let Self { scan, path } = *self;
        fs::rename(&path, path.with_extension("fixture-parked")).unwrap();
        fs::write(&path, b"fixture replacement").unwrap();
        scan.observe_references(references).await
    }

    async fn finish(self: Box<Self>) -> Result<CaptureFilesystemEvidence, CapabilityError> {
        self.scan.finish().await
    }
}

#[tokio::test]
async fn identity_change_between_capture_observation_and_reference_walk_is_reported() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    let catalog = Arc::new(SqliteStore::new(
        open_read_only(&library.database).await.unwrap(),
    ));
    let inventory = CaptureSourceInventoryService::new(
        catalog,
        Arc::new(ChangingAdapter {
            adapter: LocalCaptureSourceInspection::new(library.root.clone()),
            path: seed.path.clone(),
        }),
    );
    let changed = inventory
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(changed.capture.status, CaptureInventoryStatus::Changed);
    assert!(changed.capture.artifacts.is_empty());
    assert!(seed.path.with_extension("fixture-parked").is_file());
    assert_eq!(fs::read(&seed.path).unwrap(), b"fixture replacement");
}

#[tokio::test]
async fn a_symlinked_session_directory_never_exposes_the_target_artifacts() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    let session = seed.path.parent().unwrap();
    let parked = library.root.join("disposable-session-target");
    fs::rename(session, &parked).unwrap();
    symlink(&parked, session).unwrap();
    let inspected = service(&library)
        .await
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert_eq!(inspected.capture.status, CaptureInventoryStatus::Uncertain);
    assert!(inspected.capture.artifacts.is_empty());
    assert!(parked.join("transcript.json").is_file());
}
