//! Resolving a recording's folder against real imported rows and disposable,
//! synthetic capture directories.
use async_trait::async_trait;
use jesinia_application::{
    audio_locations::AudioLocationWrites,
    capture::CaptureSessionId,
    recording_folder::{RecordingFolderUnavailable as Unavailable, *},
    recording_work::RecordingWorkQueries,
    *,
};
use jesinia_database::{SqliteStore, create_empty, migrate, open_existing};
use jesinia_domain::{AudioTrack, ImportBundle, TrackKind};
use jesinia_infrastructure::{artifacts::MacParakeetArtifacts, native::LocalRecordingFolders};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::Arc,
};

struct Library {
    _temp: tempfile::TempDir,
    root: PathBuf,
    store: Arc<SqliteStore>,
}

impl Library {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("library");
        fs::create_dir(&root).unwrap();
        let database = root.join("jesinia.db");
        create_empty(&database).await.unwrap();
        migrate(&database).await.unwrap();
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        Self {
            _temp: temp,
            root,
            store,
        }
    }

    fn service(&self) -> RecordingFolderService {
        self.service_with(Arc::new(LocalRecordingFolders::new(self.root.clone())))
    }

    fn service_with(
        &self,
        inspection: Arc<dyn RecordingFolderInspection>,
    ) -> RecordingFolderService {
        RecordingFolderService::new(
            self.store.clone(),
            self.store.clone(),
            self.store.clone(),
            inspection,
        )
    }

    /// A native capture as the app leaves it, imported through its real adapter.
    async fn capture(&self, system: bool) -> Capture {
        let session = CaptureSessionId::parse(&new_id()).unwrap();
        let folder = self.root.join("captures").join(session.as_str());
        write_capture(&folder, session.as_str(), system);
        let bundle = self.import(&folder).await;
        Capture {
            id: bundle.recording.id,
            tracks: bundle.tracks,
            folder: folder.canonicalize().unwrap(),
            session,
        }
    }

    async fn import(&self, folder: &Path) -> ImportBundle {
        let mut found = MacParakeetArtifacts.discover(folder).await.unwrap();
        let bundle = found.recordings.remove(0);
        assert!(self.store.import(&bundle).await.unwrap());
        bundle
    }

    async fn point(&self, track: &AudioTrack, path: &Path) -> AudioTrack {
        let mut moved = track.clone();
        moved.path = path.to_str().unwrap().into();
        assert!(self.store.replace_locator(track, &moved).await.unwrap());
        moved
    }

    async fn remove_intentionally(&self, track: &AudioTrack) {
        let mut removed = track.clone();
        removed.path = String::new();
        removed.available = false;
        removed.provenance["intentional_removal_plan_id"] = json!("fixture-plan");
        assert!(self.store.replace_locator(track, &removed).await.unwrap());
    }
}

struct Capture {
    id: String,
    session: CaptureSessionId,
    folder: PathBuf,
    tracks: Vec<AudioTrack>,
}

fn write_json(folder: &Path, name: &str, value: Value) {
    fs::write(folder.join(name), serde_json::to_vec(&value).unwrap()).unwrap();
}

/// Half a second of signed 16-bit mono silence in the CAF container.
fn audio(folder: &Path, name: &str) {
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
    fs::write(folder.join(name), bytes).unwrap();
}

fn write_capture(folder: &Path, id: &str, system: bool) {
    fs::create_dir_all(folder).unwrap();
    write_json(
        folder,
        "session.json",
        json!({"id": id, "title": "Synthetic", "created_at": "2026-01-01T00:00:00Z",
            "microphone_uid": "fixture-mic", "system_audio": system, "dictation": false}),
    );
    write_json(
        folder,
        "manifest.json",
        json!({"schema": "com.parakeet.local.capture", "schemaVersion": 1,
            "meeting": {"id": id, "title": "Synthetic", "createdAt": "2026-01-01T00:00:00Z"}}),
    );
    write_json(
        folder,
        "meeting-recording-metadata.json",
        json!({"requestedMicrophoneUID": "fixture-mic", "requestedSystemAudio": system}),
    );
    audio(folder, "microphone-raw.caf");
    if system {
        audio(folder, "system-raw.caf");
    }
}

/// Every entry under a directory, with its bytes and modification time.
fn tree(path: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        let metadata = fs::symlink_metadata(&path).unwrap();
        if metadata.is_dir() {
            entries.extend(tree(&path));
        }
        let bytes = if metadata.is_file() && !path.to_string_lossy().contains("jesinia.db") {
            fs::read(&path).unwrap()
        } else {
            Vec::new()
        };
        if !path.to_string_lossy().contains("jesinia.db") {
            entries.insert(path, (bytes, metadata.modified().unwrap()));
        }
    }
    entries
}

async fn refused(service: &RecordingFolderService, id: &str) -> Unavailable {
    match service.resolve(id).await {
        Err(ResolveRecordingFolderError::Unavailable(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn dual_and_single_captures_resolve_their_own_folder_without_writing() {
    let library = Library::new().await;
    let dual = library.capture(true).await;
    let single = library.capture(false).await;
    let service = library.service();
    let before = tree(&library.root);

    let found = service.resolve(&dual.id).await.unwrap();
    assert_eq!(found.folder.path, dual.folder);
    assert_eq!(
        found.folder.audio,
        [TrackKind::Microphone, TrackKind::System]
    );
    assert!(found.folder.missing_audio.is_empty() && found.removed_audio.is_empty());
    assert!(!found.folder.unrecognized_entries);
    assert_eq!(service.revalidate(&found).await.unwrap(), found);

    let one = service.resolve(&single.id).await.unwrap();
    assert_eq!(one.folder.path, single.folder);
    assert_eq!(one.folder.audio, [TrackKind::Microphone]);
    assert_ne!(one.folder.identity, found.folder.identity);

    assert_eq!(tree(&library.root), before);
    assert_eq!(
        refused(&service, "recording-gone").await,
        Unavailable::NotFound
    );
}

#[tokio::test]
async fn removed_and_missing_audio_are_reported_or_refused() {
    let library = Library::new().await;
    let service = library.service();

    let partly = library.capture(true).await;
    fs::remove_file(partly.folder.join("system-raw.caf")).unwrap();
    let found = service.resolve(&partly.id).await.unwrap();
    assert_eq!(found.folder.audio, [TrackKind::Microphone]);
    assert_eq!(found.folder.missing_audio, [TrackKind::System]);
    fs::write(partly.folder.join("microphone-raw.caf"), b"").unwrap();
    assert_eq!(
        refused(&service, &partly.id).await,
        Unavailable::AudioMissing
    );

    let removed = library.capture(true).await;
    library.remove_intentionally(&removed.tracks[1]).await;
    let found = service.resolve(&removed.id).await.unwrap();
    assert_eq!(found.removed_audio, [TrackKind::System]);
    assert!(found.folder.missing_audio.is_empty());
    library.remove_intentionally(&removed.tracks[0]).await;
    assert_eq!(
        refused(&service, &removed.id).await,
        Unavailable::AudioRemoved
    );

    let gone = library.capture(false).await;
    let earlier = service.resolve(&gone.id).await.unwrap();
    fs::remove_dir_all(&gone.folder).unwrap();
    assert!(matches!(
        service.revalidate(&earlier).await,
        Err(ResolveRecordingFolderError::Unavailable(
            Unavailable::FolderMissing
        ))
    ));
}

#[tokio::test]
async fn imports_and_mixed_roots_never_resolve() {
    let library = Library::new().await;
    let service = library.service();
    let outside = library.root.parent().unwrap().join("elsewhere");

    // A MacParakeet folder, and a Jesinia capture folder from somewhere else.
    let legacy = outside.join("legacy");
    fs::create_dir_all(&legacy).unwrap();
    write_json(
        &legacy,
        "manifest.json",
        json!({"schemaVersion": 1, "meeting": {"id": "legacy-fixture"}}),
    );
    fs::write(legacy.join("microphone-raw.m4a"), b"legacy").unwrap();
    let imported = library.import(&legacy).await;
    let foreign = CaptureSessionId::parse(&new_id()).unwrap();
    let copy = outside.join(foreign.as_str());
    write_capture(&copy, foreign.as_str(), false);
    let copied = library.import(&copy).await;
    let before = tree(&outside);
    assert_eq!(
        refused(&service, &imported.recording.id).await,
        Unavailable::Imported
    );
    assert_eq!(
        refused(&service, &copied.recording.id).await,
        Unavailable::OutsideLibrary
    );
    assert_eq!(tree(&outside), before);

    for (kind, key, expected) in [
        ("file", "file:fixture", Unavailable::Imported),
        ("youtube", "youtube:fixture", Unavailable::NotACapture),
    ] {
        let mut bundle = copied.clone();
        bundle.recording.id = format!("recording-{kind}");
        bundle.recording.source_key = key.into();
        bundle.recording.source_kind = kind.into();
        bundle.recording.metadata = json!({});
        bundle.tracks.clear();
        bundle.segments.clear();
        library.store.import(&bundle).await.unwrap();
        assert_eq!(refused(&service, &bundle.recording.id).await, expected);
    }

    // One native source relinked elsewhere, or to another capture.
    let mixed = library.capture(true).await;
    let other = library.capture(true).await;
    fs::write(outside.join("system-raw.caf"), b"elsewhere").unwrap();
    let mut track = mixed.tracks[1].clone();
    for path in [
        outside.join("system-raw.caf"),
        other.folder.join("system-raw.caf"),
        library.root.join("system-raw.caf"),
    ] {
        track = library.point(&track, &path).await;
        assert_eq!(
            refused(&service, &mixed.id).await,
            Unavailable::OutsideLibrary,
            "{path:?}"
        );
    }
}

#[tokio::test]
async fn unsafe_names_are_refused() {
    let library = Library::new().await;
    let service = library.service();
    let capture = library.capture(true).await;
    fs::create_dir(capture.folder.join("sub")).unwrap();
    fs::write(capture.folder.join("sub/microphone-raw.caf"), b"nested").unwrap();
    fs::write(capture.folder.join("notes.txt"), b"unrelated").unwrap();
    let mut track = capture.tracks[0].clone();
    for name in [
        "sub/microphone-raw.caf",
        "../microphone-raw.caf",
        "sub/../microphone-raw.caf",
        "notes.txt",
        // Another source's file, and a recognized sidecar.
        "system-raw.caf",
        "manifest.json",
    ] {
        track = library.point(&track, &capture.folder.join(name)).await;
        assert_eq!(
            refused(&service, &capture.id).await,
            Unavailable::OutsideLibrary,
            "{name}"
        );
    }
}

#[tokio::test]
async fn links_and_foreign_identities_are_refused() {
    let library = Library::new().await;
    let service = library.service();
    let elsewhere = library.root.parent().unwrap().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();

    for name in [
        "microphone-raw.caf",
        "manifest.json",
        "session.json",
        "meeting-recording-metadata.json",
    ] {
        let capture = library.capture(false).await;
        let target = elsewhere.join(format!("{}-{name}", capture.session.as_str()));
        fs::rename(capture.folder.join(name), &target).unwrap();
        symlink(&target, capture.folder.join(name)).unwrap();
        assert_eq!(
            refused(&service, &capture.id).await,
            Unavailable::UnsafeFile,
            "symlink {name}"
        );
        fs::remove_file(capture.folder.join(name)).unwrap();
        fs::hard_link(&target, capture.folder.join(name)).unwrap();
        assert_eq!(
            refused(&service, &capture.id).await,
            Unavailable::UnsafeFile,
            "hard link {name}"
        );
    }

    let linked = library.capture(false).await;
    let moved = elsewhere.join(linked.session.as_str());
    fs::rename(&linked.folder, &moved).unwrap();
    symlink(&moved, &linked.folder).unwrap();
    assert_eq!(
        refused(&service, &linked.id).await,
        Unavailable::UnsafeFolder
    );

    let wrong = library.capture(false).await;
    let other = new_id();
    write_json(
        &wrong.folder,
        "manifest.json",
        json!({"schema": "com.parakeet.local.capture", "schemaVersion": 1, "meeting": {"id": other}}),
    );
    assert_eq!(
        refused(&service, &wrong.id).await,
        Unavailable::IdentityConflict
    );
    fs::remove_file(wrong.folder.join("manifest.json")).unwrap();
    fs::remove_file(wrong.folder.join("session.json")).unwrap();
    assert_eq!(
        refused(&service, &wrong.id).await,
        Unavailable::Unidentified
    );

    // Last, since it affects every capture: the captures directory is a link.
    let any = library.capture(false).await;
    let captures = elsewhere.join("captures");
    fs::rename(library.root.join("captures"), &captures).unwrap();
    symlink(&captures, library.root.join("captures")).unwrap();
    assert_eq!(refused(&service, &any.id).await, Unavailable::UnsafeFolder);
}

/// Changes something after the files were read and before the answer returns.
struct Meanwhile {
    folders: LocalRecordingFolders,
    relink: Option<(Arc<SqliteStore>, Box<AudioTrack>)>,
}

#[async_trait]
impl RecordingFolderInspection for Meanwhile {
    async fn inspect(
        &self,
        target: RecordingFolderTarget,
    ) -> Result<Result<ObservedRecordingFolder, Unavailable>, CapabilityError> {
        let observed = self.folders.inspect(target).await;
        if let Some((store, track)) = &self.relink {
            let mut moved = track.clone();
            moved.path.push_str(".moved");
            store.replace_locator(track, &moved).await.unwrap();
        }
        observed
    }
}

struct Removing;

#[async_trait]
impl RecordingWorkQueries for Removing {
    async fn recording_work_blocked(&self, _: &str) -> Result<bool, PersistenceError> {
        Ok(true)
    }
}

#[tokio::test]
async fn stale_selections_and_removal_are_refused() {
    let library = Library::new().await;
    let capture = library.capture(true).await;
    let service = library.service();
    let earlier = service.resolve(&capture.id).await.unwrap();

    // The same names in a different directory aren't the folder that was checked.
    let aside = library.root.join("captures/aside");
    fs::rename(&capture.folder, &aside).unwrap();
    write_capture(&capture.folder, capture.session.as_str(), true);
    assert!(matches!(
        service.revalidate(&earlier).await,
        Err(ResolveRecordingFolderError::Unavailable(
            Unavailable::Changed
        ))
    ));

    let racing = library.service_with(Arc::new(Meanwhile {
        folders: LocalRecordingFolders::new(library.root.clone()),
        relink: Some((library.store.clone(), Box::new(capture.tracks[0].clone()))),
    }));
    assert_eq!(refused(&racing, &capture.id).await, Unavailable::Changed);

    let removing = RecordingFolderService::new(
        library.store.clone(),
        library.store.clone(),
        Arc::new(Removing),
        Arc::new(Meanwhile {
            folders: LocalRecordingFolders::new(library.root.clone()),
            relink: None,
        }),
    );
    assert_eq!(
        refused(&removing, &capture.id).await,
        Unavailable::RemovalInProgress
    );
}

#[tokio::test]
async fn finder_metadata_is_ignored_and_other_names_are_reported() {
    let library = Library::new().await;
    let capture = library.capture(false).await;
    let service = library.service();
    fs::write(capture.folder.join(".DS_Store"), b"view settings").unwrap();
    let before = tree(&library.root);
    let found = service.resolve(&capture.id).await.unwrap();
    assert!(!found.folder.unrecognized_entries);
    assert_eq!(tree(&library.root), before);
    fs::write(capture.folder.join("notes.txt"), b"unrelated").unwrap();
    let found = service.resolve(&capture.id).await.unwrap();
    assert!(found.folder.unrecognized_entries);
}
