use super::{
    capture_source_inventory::captured_sidecars,
    locked_audio_review::{approval, review, service as locked_service},
    owned_audio_settlement::{locking, staging_path},
    *,
};
use parakeet_application::storage::content::{
    artifact_inventory::{ArtifactNameState, LedgerNamePair, LedgerPhase},
    capture_inventory::{CaptureArtifactKind, CaptureArtifactReview, CaptureInventoryStatus},
    exact_files::*,
    exact_review::ExactContentReviewService,
    inventory::ContentInventoryScope,
    removal::{
        AudioRemovalJournal, AudioRestorationService, OwnedAudioScope, OwnedAudioScopeInspection,
    },
};
use parakeet_infrastructure::{cleanup::StorageGate, storage::LocalExactOwnedFileInspection};
use sqlx::Row;
use std::{
    io::{Seek, SeekFrom, Write},
    os::unix::fs::PermissionsExt,
};

const LARGE: u64 = 40 * 1024 * 1024 + 137;

pub(super) fn adapter(library: &Library) -> LocalExactOwnedFileInspection {
    LocalExactOwnedFileInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    }
}

pub(super) async fn services(
    library: &Library,
    observer: impl ExactOwnedFileInspection + 'static,
) -> (
    ExactContentReviewService,
    ExactOwnedFileReviewService,
    OwnedAudioScope,
) {
    let store = Arc::new(SqliteStore::new(
        open_read_only(&library.database).await.unwrap(),
    ));
    let scope = LocalStorageInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    }
    .owned_audio_scope()
    .await
    .unwrap();
    (
        ExactContentReviewService::new(store.clone()),
        ExactOwnedFileReviewService::new(store, Arc::new(observer)),
        scope,
    )
}

pub(super) async fn gate(library: &Library) -> StorageGate {
    let gate = StorageGate::for_database(&library.database).unwrap();
    drop(gate.acquire(false).await.unwrap());
    gate
}

fn name(report: &ExactOwnedFileReview, kind: CaptureArtifactKind) -> &ExactCaptureNameReport {
    report
        .capture_names
        .iter()
        .find(|entry| entry.kind == kind)
        .unwrap()
}

#[tokio::test]
async fn native_capture_binds_large_owned_source_and_sidecars_to_the_requested_scope() {
    let library = Library::new().await;
    let seed = library.seed_audio(A, None, &TEXT, Some(LARGE)).await;
    captured_sidecars(&library, &seed, A);
    let other = library.seed(B, None, &TEXT).await;
    captured_sidecars(&library, &other, B);
    gate(&library).await;
    let (exact, files, physical) = services(&library, adapter(&library)).await;
    let transcript = exact
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    let whole = exact
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();

    let start = std::time::Instant::now();
    let saved = files.inspect(&transcript.stamp, &physical).await.unwrap();
    eprintln!(
        "exact capture review of {LARGE} bytes: {} ms",
        start.elapsed().as_millis()
    );
    assert_eq!(saved.capture_status, CaptureInventoryStatus::Observed);
    assert!(!saved.incomplete_capture);
    assert_eq!(
        name(&saved, CaptureArtifactKind::MicrophoneAudio).state,
        ArtifactNameState::Verified
    );
    assert_eq!(
        name(&saved, CaptureArtifactKind::MicrophoneAudio).treatment,
        CaptureArtifactReview::PreserveSourceAudio
    );
    for sidecar in [
        CaptureArtifactKind::Request,
        CaptureArtifactKind::Manifest,
        CaptureArtifactKind::Report,
        CaptureArtifactKind::Controller,
        CaptureArtifactKind::Events,
        CaptureArtifactKind::Transcript,
    ] {
        assert_eq!(name(&saved, sidecar).state, ArtifactNameState::Verified);
    }
    assert_eq!(
        name(&saved, CaptureArtifactKind::SystemAudio).state,
        ArtifactNameState::Absent
    );
    let whole = files.inspect(&whole.stamp, &physical).await.unwrap();
    assert_eq!(
        name(&whole, CaptureArtifactKind::MicrophoneAudio).treatment,
        CaptureArtifactReview::ReviewSourceOwnership
    );
    assert!(!saved.binding.matches(&whole.binding));

    fs::write(
        other.path.parent().unwrap().join("transcript.json"),
        "unrelated: malformed",
    )
    .unwrap();
    let again = files.inspect(&transcript.stamp, &physical).await.unwrap();
    assert!(saved.binding.matches(&again.binding));
    let encoded = serde_json::to_string(&saved).unwrap();
    for text in [
        "fixture-private",
        seed.path.to_str().unwrap(),
        &seed.id,
        &other.id,
        "microphone-raw.caf",
        "binding",
        "sha256",
    ] {
        assert!(!encoded.contains(text));
    }
    assert_eq!(fs::metadata(&seed.path).unwrap().len(), LARGE);
    assert!(!library.root.join("playback").exists());
    assert!(!library.root.join("models").exists());
    assert!(!library.root.join("fixture.db.processing-leases").exists());
}

#[tokio::test]
async fn verified_large_recovery_names_preserve_live_and_terminal_receipts() {
    let library = Library::new().await;
    let seed = library
        .seed_sources(A, None, &TEXT, Some(LARGE), true)
        .await;
    captured_sidecars(&library, &seed, A);
    let system = seed.path.with_file_name("system-raw.caf");
    fs::File::create(&system).unwrap().set_len(LARGE).unwrap();
    let track = fixture_audio_track(&seed.id, "system-fixture", TrackKind::System, &system).await;
    sqlx::query("UPDATE tracks SET data=?1 WHERE id=?2")
        .bind(serde_json::to_string(&track).unwrap())
        .bind(&track.id)
        .execute(&library.pool)
        .await
        .unwrap();
    let plan = review(&library, &seed).await;
    let store = library.store.clone();
    let held = locked_service(&library)
        .with_revalidated(approval(&plan), |checked| async move {
            checked.record_intent(&*store, NOW).await
        })
        .await
        .unwrap()
        .unwrap();
    drop(held);
    let ordinal = 0;
    let original = Path::new(&plan.evidence.tracks[ordinal].saved_path);
    let stage = staging_path(&library, &plan, ordinal as u32);
    fs::create_dir_all(stage.parent().unwrap()).unwrap();
    for parent in stage
        .parent()
        .unwrap()
        .ancestors()
        .take_while(|path| *path != library.root)
    {
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    }
    // Simulate a previously interrupted staging operation on this fixture.
    sqlx::query(
        "UPDATE owned_audio_recovery_entries SET state='moving' WHERE plan_id=?1 AND ordinal=?2",
    )
    .bind(&plan.evidence.id)
    .bind(ordinal as i64)
    .execute(&library.pool)
    .await
    .unwrap();
    fs::rename(original, &stage).unwrap();
    let (exact, files, scope) = services(&library, adapter(&library)).await;
    let live = exact
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let report = files.inspect(&live.stamp, &scope).await.unwrap();
    assert_eq!(report.live_journals, 1);
    assert_eq!(report.terminal_journals, 0);
    let recovery = &report.recovery[&LedgerPhase::Live];
    assert_eq!(recovery.pairs[&LedgerNamePair::StagedOnly], 1);
    assert_eq!(recovery.pairs[&LedgerNamePair::OriginalOnly], 1);
    assert_eq!(recovery.inconsistent_entries, 1);
    assert_eq!(fs::metadata(&stage).unwrap().len(), LARGE);
    assert!(!original.exists());

    let foreign = library.seed(B, None, &TEXT).await;
    set_reference(&library, &foreign.track, &stage).await;
    let referenced = exact
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let report = files.inspect(&referenced.stamp, &scope).await.unwrap();
    assert!(report.aliases.conflicting_references >= 1);
    assert!(!report.aliases.clear());
    set_reference(&library, &foreign.track, &foreign.path).await;
    let live = exact
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();

    edit_restore_mtime(&stage);
    let changed = files.inspect(&live.stamp, &scope).await.unwrap();
    assert_eq!(
        changed.recovery[&LedgerPhase::Live].staged[&ArtifactNameState::Changed],
        1
    );
    restore_synthetic_byte(&stage);

    AudioRestorationService::new(library.store.clone(), locking(&library))
        .restore(approval(&plan), NOW + 10)
        .await
        .unwrap();
    assert!(matches!(
        files.inspect(&live.stamp, &scope).await,
        Err(InspectExactFilesError::Stale)
    ));
    let terminal = exact
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    let report = files.inspect(&terminal.stamp, &scope).await.unwrap();
    assert_eq!(report.terminal_journals, 1);
    assert_eq!(report.live_journals, 0);
    assert_eq!(
        report.recovery[&LedgerPhase::Restored].pairs[&LedgerNamePair::OriginalOnly],
        2
    );
    assert!(original.is_file() && !stage.exists());
}

async fn set_reference(library: &Library, track: &str, path: &Path) {
    sqlx::query("UPDATE tracks SET data=json_set(data, '$.path', ?1) WHERE id=?2")
        .bind(path.to_str().unwrap())
        .bind(track)
        .execute(&library.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn library_alias_closure_reaches_external_and_late_references_with_bounded_scans() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let sidecar = seed.path.with_file_name("transcript.json");
    let external = tempfile::tempdir().unwrap();
    let alias = external.path().join("saved-alias");
    symlink(&sidecar, &alias).unwrap();
    sqlx::query(
        "WITH RECURSIVE n(i) AS (VALUES (1) UNION ALL SELECT i+1 FROM n WHERE i<2055)
         INSERT INTO tracks(id, recording_id, data)
         SELECT printf('zz-%06d',i), ?1, json_object('id', printf('zz-%06d',i),
             'recording_id', ?1, 'path', ?2 || printf('/unrelated-%06d.m4a',i)) FROM n",
    )
    .bind(&other.id)
    .bind(library.root.join("unrelated-synthetic").to_str().unwrap())
    .execute(&library.pool)
    .await
    .unwrap();
    let (exact, files, physical) = services(&library, adapter(&library)).await;
    let scope = ContentInventoryScope::TranscriptOnly;
    let reviewed = exact.inspect(&seed.id, scope).await.unwrap();
    let start = std::time::Instant::now();
    let clean = files.inspect(&reviewed.stamp, &physical).await.unwrap();
    assert!(clean.aliases.clear(), "{:?}", clean.aliases);
    assert_eq!(clean.aliases.pages, 13);
    let references = clean.aliases.references;
    assert!(references >= 2057);
    eprintln!(
        "alias closure: {} reference observations in {} page reads per pass, two passes in {} ms",
        references,
        clean.aliases.pages,
        start.elapsed().as_millis()
    );

    set_reference(&library, "zz-002055", &alias).await;
    let reviewed = exact.inspect(&seed.id, scope).await.unwrap();
    let aliased = files.inspect(&reviewed.stamp, &physical).await.unwrap();
    assert_eq!(aliased.aliases.conflicting_references, 1);
    assert_eq!(aliased.aliases.unresolved_references, 0);
    assert_eq!(aliased.aliases.references, references);
    assert!(!clean.binding.matches(&aliased.binding));
    let json = serde_json::to_string(&aliased).unwrap();
    for private in [
        "unrelated-synthetic",
        "saved-alias",
        "zz-002055",
        "transcript.json",
        &other.id,
    ] {
        assert!(!json.contains(private));
    }
    let plan = sqlx::query(&format!(
        "EXPLAIN QUERY PLAN {}",
        include_str!("../../src/storage/exact_alias_tracks.sql")
    ))
    .bind("zz-001024")
    .fetch_all(&library.pool)
    .await
    .unwrap();
    assert!(plan.iter().any(|row| {
        let line = row.get::<String, _>("detail");
        line.contains("SEARCH t USING INDEX") && line.contains("id>?")
    }));
    assert!(!library.root.join("playback").exists());
    assert!(sidecar.is_file());
}

#[tokio::test]
async fn historical_and_malformed_claims_withhold_proof_without_adopting_transient_files() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let sidecar = seed.path.with_file_name("transcript.json");
    let clipboard = library.root.join("clipboard-recovery");
    fs::write(&clipboard, b"synthetic outside the claim set").unwrap();
    let external = tempfile::tempdir().unwrap();
    let folder_alias = external.path().join("saved-folder");
    symlink(sidecar.parent().unwrap(), &folder_alias).unwrap();
    sqlx::query("UPDATE runs SET data=json_set(data,'$.configuration.track',json_object('recording_id',?1,'path',?2)) WHERE id=?3")
        .bind(&other.id).bind(sidecar.to_str().unwrap()).bind(&other.run)
        .execute(&library.pool).await.unwrap();
    sqlx::query("UPDATE tracks SET data=json_set(data,'$.path',json_array(?1)) WHERE id=?2")
        .bind(sidecar.to_str().unwrap())
        .bind(&other.track)
        .execute(&library.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO runs VALUES ('duplicate-foreign-source', ?1, 'transcription', 'failed', ?2)",
    )
    .bind(&other.id)
    .bind(format!(
        r#"{{"configuration":{{}},"configuration":{{"track":{}}}}}"#,
        json!({"recording_id":other.id,"path":sidecar})
    ))
    .execute(&library.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE recordings SET metadata=json_set(metadata,'$.source_folder',?1) WHERE id=?2",
    )
    .bind(folder_alias.to_str().unwrap())
    .bind(&other.id)
    .execute(&library.pool)
    .await
    .unwrap();
    let (exact, files, physical) = services(&library, adapter(&library)).await;
    let reviewed = exact
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    let report = files.inspect(&reviewed.stamp, &physical).await.unwrap();
    assert_eq!(report.aliases.conflicting_references, 2);
    assert_eq!(report.aliases.unresolved_references, 2);
    assert!(!report.aliases.clear());
    let unbound = super::processing_artifact_inventory::id(909);
    let payload = super::recovery_artifact_inventory::scratch(&library, &unbound, "request.json");
    super::recovery_artifact_inventory::save_cleanup(
        &library,
        super::recovery_artifact_inventory::review_id(909),
        vec![payload],
        parakeet_application::cleanup::CleanupState::Reviewed,
    )
    .await;
    let reviewed = exact
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    let report = files.inspect(&reviewed.stamp, &physical).await.unwrap();
    assert!(report.aliases.unattributed_scratch_claims);
    assert!(!report.aliases.clear());
    assert_eq!(
        fs::read(&clipboard).unwrap(),
        b"synthetic outside the claim set"
    );
}

#[tokio::test]
async fn exact_managed_media_is_streamed_and_preserved_in_transcript_scope() {
    let library = Library::new().await;
    let source_key = "youtube:synthetic_video";
    let recording = parakeet_domain::stable_id("recording", source_key);
    let path = library.root.join("media/synthetic_video/source.m4a");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::File::create(&path).unwrap().set_len(LARGE).unwrap();
    let metadata_path = path.with_file_name("metadata.json");
    let metadata = json!({"id":"synthetic_video", "title":"private media fixture"});
    fs::write(
        &metadata_path,
        serde_json::to_vec_pretty(&metadata).unwrap(),
    )
    .unwrap();
    let track = fixture_audio_track(&recording, "managed-track", TrackKind::File, &path).await;
    library
        .store
        .import(&ImportBundle {
            recording: Recording {
                id: recording.clone(),
                source_key: source_key.into(),
                source_kind: "youtube".into(),
                source_title: "Synthetic media".into(),
                title_override: None,
                generated_title: None,
                created_at: THEN.into(),
                duration_ms: Some(1000),
                metadata: json!({}),
            },
            tracks: vec![track],
            segments: vec![],
            original: metadata,
            warnings: vec![],
        })
        .await
        .unwrap();
    gate(&library).await;
    let (exact, files, physical) = services(&library, adapter(&library)).await;
    for (scope, treatment) in [
        (
            ContentInventoryScope::WholeRecording,
            CaptureArtifactReview::ReviewSourceOwnership,
        ),
        (
            ContentInventoryScope::TranscriptOnly,
            CaptureArtifactReview::PreserveSourceAudio,
        ),
    ] {
        let reviewed = exact.inspect(&recording, scope).await.unwrap();
        let report = files.inspect(&reviewed.stamp, &physical).await.unwrap();
        let media = name(&report, CaptureArtifactKind::ManagedAudio);
        assert_eq!(media.state, ArtifactNameState::Verified);
        assert_eq!(media.treatment, treatment);
        let sidecar = name(&report, CaptureArtifactKind::ManagedMetadata);
        assert_eq!(sidecar.state, ArtifactNameState::Verified);
        assert_eq!(
            sidecar.treatment,
            if scope == ContentInventoryScope::WholeRecording {
                CaptureArtifactReview::ReviewRecoveryEvidence
            } else {
                CaptureArtifactReview::PreserveSourceMetadata
            }
        );
        assert_eq!(
            report.aliases.names,
            2 * usize::from(scope == ContentInventoryScope::WholeRecording)
        );
        assert!(report.aliases.clear(), "{:?}", report.aliases);
        assert!(
            !serde_json::to_string(&report)
                .unwrap()
                .contains("private media fixture")
        );
    }
    let marker_path = path.with_file_name("import.lock");
    assert!(!marker_path.exists());
    let marker = fs::File::create(marker_path).unwrap();
    marker.try_lock().unwrap();
    let reviewed = exact
        .inspect(&recording, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let busy = files.inspect(&reviewed.stamp, &physical).await.unwrap();
    assert_eq!(busy.capture_status, CaptureInventoryStatus::Busy);
    assert!(busy.incomplete_capture);
    drop(marker);
    edit_restore_mtime(&path);
    fs::write(&metadata_path, b"{}").unwrap();
    let reviewed = exact
        .inspect(&recording, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let report = files.inspect(&reviewed.stamp, &physical).await.unwrap();
    assert_eq!(
        name(&report, CaptureArtifactKind::ManagedAudio).state,
        ArtifactNameState::Changed
    );
    assert_eq!(
        name(&report, CaptureArtifactKind::ManagedMetadata).state,
        ArtifactNameState::Conflict
    );
    assert!(report.incomplete_capture);
}

fn rewrite_preserving_mtime(path: &Path, value: u8) {
    let before = fs::metadata(path).unwrap().modified().unwrap();
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::End(-1)).unwrap();
    file.write_all(&[value]).unwrap();
    file.set_times(fs::FileTimes::new().set_modified(before))
        .unwrap();
}

fn edit_restore_mtime(path: &Path) {
    rewrite_preserving_mtime(path, 0xad);
}

fn restore_synthetic_byte(path: &Path) {
    rewrite_preserving_mtime(path, 0);
}

#[tokio::test]
async fn changed_source_and_non_exclusive_names_never_get_verified() {
    let library = Library::new().await;
    let seed = library.seed_audio(A, None, &TEXT, Some(LARGE)).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let (exact, files, scope) = services(&library, adapter(&library)).await;
    let reviewed = exact
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    edit_restore_mtime(&seed.path);
    let changed = files.inspect(&reviewed.stamp, &scope).await.unwrap();
    assert_eq!(
        name(&changed, CaptureArtifactKind::MicrophoneAudio).state,
        ArtifactNameState::Changed
    );
    assert!(changed.incomplete_capture);

    let saved = library.root.join("other-owned-file");
    fs::rename(&seed.path, &saved).unwrap();
    symlink(&saved, &seed.path).unwrap();
    let report = files.inspect(&reviewed.stamp, &scope).await.unwrap();
    assert_eq!(
        name(&report, CaptureArtifactKind::MicrophoneAudio).state,
        ArtifactNameState::SymbolicLink
    );
    fs::rename(&seed.path, library.root.join("kept-synthetic-link")).unwrap();
    fs::hard_link(&saved, &seed.path).unwrap();
    let report = files.inspect(&reviewed.stamp, &scope).await.unwrap();
    assert_eq!(
        name(&report, CaptureArtifactKind::MicrophoneAudio).state,
        ArtifactNameState::Shared
    );

    let transcript = seed.path.parent().unwrap().join("transcript.json");
    fs::rename(
        &transcript,
        transcript.with_file_name("unbound-source-copy"),
    )
    .unwrap();
    symlink(&saved, &transcript).unwrap();
    let report = files.inspect(&reviewed.stamp, &scope).await.unwrap();
    assert_eq!(
        name(&report, CaptureArtifactKind::Transcript).state,
        ArtifactNameState::SymbolicLink
    );
}

#[tokio::test]
async fn read_only_guards_reject_wrong_root_and_active_owners_and_exclude_external_sources() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    let other = Library::new().await;
    let (exact, files, scope) = services(&library, adapter(&library)).await;
    let reviewed = exact
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert!(matches!(
        files.inspect(&reviewed.stamp, &scope).await,
        Err(InspectExactFilesError::Guard(
            ExactFileGuardError::UncertainOwnership
        ))
    ));
    assert!(!library.root.join("fixture.db.storage-access.lock").exists());
    let gate = gate(&library).await;
    let owner = gate.acquire(false).await.unwrap();
    assert!(matches!(
        files.inspect(&reviewed.stamp, &scope).await,
        Err(InspectExactFilesError::Guard(ExactFileGuardError::Busy))
    ));
    drop(owner);
    let capture_marker = fs::File::open(library.root.join("capture.lock")).unwrap();
    capture_marker.try_lock().unwrap();
    assert!(matches!(
        files.inspect(&reviewed.stamp, &scope).await,
        Err(InspectExactFilesError::Guard(ExactFileGuardError::Busy))
    ));
    drop(capture_marker);

    let (_, wrong, _) = services(
        &library,
        LocalExactOwnedFileInspection {
            root: other.root.clone(),
            database: library.database.clone(),
        },
    )
    .await;
    assert!(matches!(
        wrong.inspect(&reviewed.stamp, &scope).await,
        Err(InspectExactFilesError::Guard(
            ExactFileGuardError::ScopeChanged
        ))
    ));
    let (_, _, wrong_db) = services(&other, adapter(&other)).await;
    assert!(matches!(
        files.inspect(&reviewed.stamp, &wrong_db).await,
        Err(InspectExactFilesError::Guard(
            ExactFileGuardError::ScopeChanged
        ))
    ));

    sqlx::query(
        "UPDATE recordings SET source_key='external:fixture',source_kind='file' WHERE id=?1",
    )
    .bind(&seed.id)
    .execute(&library.pool)
    .await
    .unwrap();
    let fresh = exact
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    let report = files.inspect(&fresh.stamp, &scope).await.unwrap();
    assert_eq!(report.capture_status, CaptureInventoryStatus::External);
    assert!(report.capture_names.is_empty() && report.incomplete_capture);
    assert!(seed.path.is_file());
}

pub(super) struct Interleave {
    pub(super) native: Arc<dyn ExactOwnedFileInspection>,
    pub(super) change: Change,
}

#[derive(Clone)]
pub(super) enum Change {
    File(PathBuf),
    PauseCapture {
        entered: Arc<tokio::sync::Notify>,
        resume: Arc<tokio::sync::Notify>,
    },
    Database(SqlitePool, String),
    SwapAlias {
        from: PathBuf,
        to: PathBuf,
    },
    LateReference {
        pool: SqlitePool,
        track: String,
        path: PathBuf,
    },
}

struct DuringPass {
    access: Box<dyn ExactOwnedFileAccess>,
    change: Change,
    track_pages: AtomicUsize,
}

#[async_trait::async_trait]
impl ExactOwnedFileInspection for Interleave {
    async fn acquire(
        &self,
        scope: &OwnedAudioScope,
    ) -> Result<Box<dyn ExactOwnedFileAccess>, ExactFileGuardError> {
        Ok(Box::new(DuringPass {
            access: self.native.acquire(scope).await?,
            change: self.change.clone(),
            track_pages: AtomicUsize::new(0),
        }))
    }
}

#[async_trait::async_trait]
impl ExactOwnedFileAccess for DuringPass {
    async fn reference_names(
        &self,
        kind: ExactReferenceKind,
        references: &[ExactSavedReference],
    ) -> Result<Vec<Option<ExactReferenceName>>, CapabilityError> {
        let result = self.access.reference_names(kind, references).await?;
        if matches!(kind, ExactReferenceKind::Track) {
            match (
                &self.change,
                self.track_pages.fetch_add(1, Ordering::Relaxed),
            ) {
                (Change::SwapAlias { from, to }, 0) => fs::rename(from, to).unwrap(),
                (Change::LateReference { pool, track, path }, 1) => {
                    sqlx::query("UPDATE tracks SET data=json_set(data,'$.path',?1) WHERE id=?2")
                        .bind(path.to_str().unwrap())
                        .bind(track)
                        .execute(pool)
                        .await
                        .unwrap();
                }
                _ => {}
            }
        }
        Ok(result)
    }

    async fn capture(
        &self,
        input: Arc<ExactCaptureInput>,
        scope: ContentInventoryScope,
        pass: ExactFilePass,
    ) -> Result<ExactCaptureObservation, CapabilityError> {
        if pass == ExactFilePass::VerifyContent
            && let Change::PauseCapture { entered, resume } = &self.change
        {
            entered.notify_one();
            resume.notified().await;
        }
        let observed = self.access.capture(input, scope, pass).await?;
        if pass == ExactFilePass::VerifyContent {
            match &self.change {
                Change::File(path) => fs::write(path, "synthetic changed while held").unwrap(),
                Change::Database(pool, id) => {
                    sqlx::query("UPDATE recordings SET generated_title='synthetic concurrent title' WHERE id=?1")
                        .bind(id).execute(pool).await.unwrap();
                }
                Change::SwapAlias { .. }
                | Change::LateReference { .. }
                | Change::PauseCapture { .. } => {}
            }
        }
        Ok(observed)
    }

    async fn journal(
        &self,
        journal: AudioRemovalJournal,
        input: Arc<ExactCaptureInput>,
        pass: ExactFilePass,
    ) -> Result<Vec<ExactRecoveryObservation>, CapabilityError> {
        self.access.journal(journal, input, pass).await
    }

    async fn processing(
        &self,
        input: ExactProcessingInput,
        pass: ExactFilePass,
    ) -> Result<ExactProcessingObservation, CapabilityError> {
        self.access.processing(input, pass).await
    }

    async fn scratch(
        &self,
        input: ExactScratchInput,
        pass: ExactFilePass,
    ) -> Result<ExactScratchObservation, CapabilityError> {
        self.access.scratch(input, pass).await
    }

    async fn verify_scope_held(&self) -> Result<bool, CapabilityError> {
        self.access.verify_scope_held().await
    }
}

#[tokio::test]
async fn reference_recheck_rejects_alias_swaps_and_commits_during_the_final_scan() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let sidecar = seed.path.with_file_name("transcript.json");
    let external = tempfile::tempdir().unwrap();
    let alias = external.path().join("alias");
    let replacement = external.path().join("replacement");
    symlink(&other.path, &alias).unwrap();
    symlink(&sidecar, &replacement).unwrap();
    set_reference(&library, &other.track, &alias).await;
    let (exact, files, physical) = services(
        &library,
        Interleave {
            native: Arc::new(adapter(&library)),
            change: Change::SwapAlias {
                from: replacement,
                to: alias,
            },
        },
    )
    .await;
    let reviewed = exact
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    assert!(matches!(
        files.inspect(&reviewed.stamp, &physical).await,
        Err(InspectExactFilesError::Changed)
    ));

    set_reference(&library, &other.track, &other.path).await;
    let (_, files, _) = services(
        &library,
        Interleave {
            native: Arc::new(adapter(&library)),
            change: Change::LateReference {
                pool: library.pool.clone(),
                track: other.track.clone(),
                path: sidecar,
            },
        },
    )
    .await;
    let reviewed = exact
        .inspect(&seed.id, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    assert!(matches!(
        files.inspect(&reviewed.stamp, &physical).await,
        Err(InspectExactFilesError::Stale)
    ));
}

#[tokio::test]
async fn interleaved_name_and_unversioned_database_changes_invalidate_the_review() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let (exact, files, scope) = services(
        &library,
        Interleave {
            native: Arc::new(adapter(&library)),
            change: Change::File(seed.path.parent().unwrap().join("transcript.json")),
        },
    )
    .await;
    let reviewed = exact
        .inspect(&seed.id, ContentInventoryScope::WholeRecording)
        .await
        .unwrap();
    assert!(matches!(
        files.inspect(&reviewed.stamp, &scope).await,
        Err(InspectExactFilesError::Changed)
    ));

    let (_, files, _) = services(
        &library,
        Interleave {
            native: Arc::new(adapter(&library)),
            change: Change::Database(library.pool.clone(), seed.id.clone()),
        },
    )
    .await;
    assert!(matches!(
        files.inspect(&reviewed.stamp, &scope).await,
        Err(InspectExactFilesError::Stale)
    ));
}

struct ParkPayload(PathBuf);

#[async_trait::async_trait]
impl parakeet_application::storage::content::removal::AudioPayloadReleaseAction for ParkPayload {
    async fn release(
        &self,
        access: parakeet_application::storage::content::removal::AudioPayloadReleaseAccess<'_>,
    ) -> Result<(), CapabilityError> {
        fs::rename(
            self.0.join(&access.staged_entry().staging_relative_path),
            self.0.join("synthetic-parked-payload"),
        )
        .map_err(CapabilityError::new)
    }
}

#[tokio::test]
async fn settled_large_payload_and_released_parent_binding_survive_cleared_locators() {
    use parakeet_application::storage::content::removal::AudioPayloadReleaseService;
    let library = Library::new().await;
    let seed = library.seed_audio(A, None, &TEXT, Some(LARGE)).await;
    captured_sidecars(&library, &seed, A);
    let plan = review(&library, &seed).await;
    super::owned_audio_settlement::stage(&library, &plan).await;
    super::owned_audio_settlement::settlement(&library)
        .settle(approval(&plan), NOW + 1)
        .await
        .unwrap();

    let (exact, files, scope) = services(&library, adapter(&library)).await;
    let style = ContentInventoryScope::WholeRecording;
    let settled = exact.inspect(&seed.id, style).await.unwrap();
    let report = files.inspect(&settled.stamp, &scope).await.unwrap();
    assert_eq!(report.live_journals, 1);
    assert_eq!(
        report.recovery[&LedgerPhase::Settled].pairs[&LedgerNamePair::StagedOnly],
        1
    );
    assert_eq!(
        report.recovery[&LedgerPhase::Settled].inconsistent_entries,
        0
    );

    AudioPayloadReleaseService::new(library.store.clone(), locking(&library))
        .release_track(
            approval(&plan),
            0,
            NOW + 2,
            Arc::new(ParkPayload(library.root.clone())),
        )
        .await
        .unwrap();
    let released = exact.inspect(&seed.id, style).await.unwrap();
    let report = files.inspect(&released.stamp, &scope).await.unwrap();
    assert_eq!(report.terminal_journals, 1);
    assert_eq!(
        report.recovery[&LedgerPhase::Released].pairs[&LedgerNamePair::BothAbsent],
        1
    );

    let staged = staging_path(&library, &plan, 0);
    let parent = staged.parent().unwrap();
    fs::rename(parent, parent.with_file_name("prior-files")).unwrap();
    fs::create_dir(parent).unwrap();
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
    let changed = files.inspect(&released.stamp, &scope).await.unwrap();
    assert_eq!(
        changed.recovery[&LedgerPhase::Released].staged[&ArtifactNameState::Changed],
        1
    );
    assert_eq!(
        changed.recovery[&LedgerPhase::Released].inconsistent_entries,
        1
    );
    assert_eq!(
        fs::metadata(library.root.join("synthetic-parked-payload"))
            .unwrap()
            .len(),
        LARGE
    );
}
