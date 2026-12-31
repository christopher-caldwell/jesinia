//! Publishing the transcript snapshot into disposable, synthetic capture folders.
use jesinia_application::{
    capture::CaptureSessionId, recording_folder::FolderIdentity, transcript_snapshot::*,
};
use jesinia_infrastructure::native::LocalTranscriptSnapshots;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
};

const PUBLISHED: &str = TRANSCRIPT_SNAPSHOT_FILE;
const TEMPORARY: &str = TRANSCRIPT_SNAPSHOT_TEMPORARY_FILE;

struct Capture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    folder: PathBuf,
    outside: PathBuf,
    session: CaptureSessionId,
}

impl Capture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("library");
        let session = CaptureSessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
        let folder = root.join("captures").join(session.as_str());
        fs::create_dir_all(&folder).unwrap();
        for (name, bytes) in [("session.json", "{}"), ("microphone-raw.caf", "audio")] {
            fs::write(folder.join(name), bytes).unwrap();
        }
        let outside = root.parent().unwrap().join("outside");
        Self {
            _temp: temp,
            root,
            folder,
            outside,
            session,
        }
    }

    fn target(&self) -> TranscriptSnapshotTarget {
        let info = fs::metadata(&self.folder).unwrap();
        TranscriptSnapshotTarget {
            session: self.session.clone(),
            folder: FolderIdentity {
                device: info.dev(),
                inode: info.ino(),
            },
        }
    }

    async fn stage(
        &self,
        body: &str,
    ) -> Result<Box<dyn StagedTranscriptSnapshot>, TranscriptSnapshotFileError> {
        LocalTranscriptSnapshots::new(self.root.clone())
            .stage(self.target(), body.into())
            .await
    }

    async fn publish(&self, body: &str) -> Result<(), TranscriptSnapshotFileError> {
        self.stage(body).await?.publish().await
    }

    fn owned(&self, body: &str) -> Vec<u8> {
        format!("{}{body}", transcript_snapshot_header(&self.session)).into_bytes()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    fn read(&self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.path(name)).ok()
    }

    /// The sidecar and audio a write must never touch.
    fn originals(&self) -> Vec<(u64, Vec<u8>)> {
        ["session.json", "microphone-raw.caf"]
            .map(|name| {
                (
                    fs::metadata(self.path(name)).unwrap().ino(),
                    fs::read(self.path(name)).unwrap(),
                )
            })
            .to_vec()
    }
}

fn private(path: &Path) -> bool {
    fs::metadata(path).unwrap().permissions().mode() & 0o777 == 0o600
}

#[tokio::test]
async fn publication_is_private_atomic_and_leaves_originals_alone() {
    let capture = Capture::new();
    let originals = capture.originals();

    let staged = capture.stage("first\n").await.unwrap();
    assert_eq!(capture.read(PUBLISHED), None);
    assert_eq!(capture.read(TEMPORARY).unwrap(), capture.owned("first\n"));
    assert!(private(&capture.path(TEMPORARY)));
    staged.publish().await.unwrap();
    assert_eq!(capture.read(PUBLISHED).unwrap(), capture.owned("first\n"));
    assert_eq!(capture.read(TEMPORARY), None);
    assert!(private(&capture.path(PUBLISHED)));

    // A reader of the old file keeps a whole old file.
    let held = fs::File::open(capture.path(PUBLISHED)).unwrap();
    let before = held.metadata().unwrap().ino();
    capture.publish("second, and longer\n").await.unwrap();
    assert_eq!(
        capture.read(PUBLISHED).unwrap(),
        capture.owned("second, and longer\n")
    );
    assert_ne!(fs::metadata(capture.path(PUBLISHED)).unwrap().ino(), before);
    assert_eq!(
        held.metadata().unwrap().len(),
        capture.owned("first\n").len() as u64
    );
    assert_eq!(capture.read(TEMPORARY), None);
    assert_eq!(capture.originals(), originals);
    assert_eq!(fs::read_dir(&capture.folder).unwrap().count(), 3);
}

#[tokio::test]
async fn writers_are_serialized_and_an_abandoned_write_publishes_nothing() {
    let capture = Capture::new();
    capture.publish("kept\n").await.unwrap();
    let first = capture.stage("unfinished\n").await.unwrap();
    assert!(matches!(
        capture.stage("second\n").await,
        Err(TranscriptSnapshotFileError::Busy)
    ));
    assert_eq!(
        capture.read(TEMPORARY).unwrap(),
        capture.owned("unfinished\n")
    );
    drop(first);
    assert_eq!(capture.read(TEMPORARY), None);
    assert_eq!(capture.read(PUBLISHED).unwrap(), capture.owned("kept\n"));
    capture.publish("next\n").await.unwrap();
}

#[tokio::test]
async fn an_interrupted_temporary_file_is_recovered_only_while_provably_ours() {
    for body in ["", "{\"text\":\"half"] {
        let capture = Capture::new();
        fs::write(capture.path(TEMPORARY), capture.owned(body)).unwrap();
        fs::set_permissions(capture.path(TEMPORARY), fs::Permissions::from_mode(0o600)).unwrap();
        capture.publish("whole\n").await.unwrap();
        assert_eq!(capture.read(PUBLISHED).unwrap(), capture.owned("whole\n"));
        assert_eq!(capture.read(TEMPORARY), None);
    }
    for mode in [0o600, 0o644] {
        for prefix in [0, 40] {
            let capture = Capture::new();
            capture.publish("kept\n").await.unwrap();
            let path = capture.path(TEMPORARY);
            let left = capture.owned("")[..prefix].to_vec();
            fs::write(&path, &left).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let before = fs::metadata(&path).unwrap();
            assert!(matches!(
                capture.publish("whole\n").await,
                Err(TranscriptSnapshotFileError::Occupied)
            ));
            let after = fs::metadata(&path).unwrap();
            assert_eq!(after.ino(), before.ino());
            assert_eq!(after.modified().unwrap(), before.modified().unwrap());
            assert_eq!(after.permissions().mode() & 0o777, mode);
            assert_eq!(capture.read(TEMPORARY), Some(left));
            assert_eq!(capture.read(PUBLISHED).unwrap(), capture.owned("kept\n"));
        }
    }
}

#[tokio::test]
async fn files_jesinia_did_not_write_are_never_replaced() {
    for name in [PUBLISHED, TEMPORARY] {
        for case in [
            "user file",
            "newer version",
            "symbolic link",
            "hard link",
            "directory",
        ] {
            let capture = Capture::new();
            let path = capture.path(name);
            fs::write(&capture.outside, capture.owned("outside\n")).unwrap();
            match case {
                "user file" => fs::write(&path, "my own notes\n").unwrap(),
                "newer version" => fs::write(
                    &path,
                    String::from_utf8(capture.owned(""))
                        .unwrap()
                        .replace("\"version\":1", "\"version\":2"),
                )
                .unwrap(),
                "symbolic link" => symlink(&capture.outside, &path).unwrap(),
                "hard link" => fs::hard_link(&capture.outside, &path).unwrap(),
                _ => fs::create_dir(&path).unwrap(),
            }
            let before = fs::symlink_metadata(&path).unwrap();
            assert!(
                matches!(
                    capture.publish("new\n").await,
                    Err(TranscriptSnapshotFileError::Occupied)
                ),
                "{name} {case}"
            );
            let after = fs::symlink_metadata(&path).unwrap();
            assert_eq!(
                (before.ino(), before.len(), before.mtime_nsec()),
                (after.ino(), after.len(), after.mtime_nsec()),
                "{name} {case}"
            );
            assert_eq!(
                fs::read(&capture.outside).unwrap(),
                capture.owned("outside\n")
            );
            // No temporary file of ours is left beside the refused name.
            assert_eq!(fs::read_dir(&capture.folder).unwrap().count(), 3);
        }
    }
}

#[tokio::test]
async fn a_name_changed_between_staging_and_publishing_stops_publication() {
    for previous in [false, true] {
        for change in [
            "destination appears or is replaced",
            "destination becomes a link",
            "destination is edited",
            "temporary file is replaced",
            "temporary file is edited",
        ] {
            if change == "destination is edited" && !previous {
                continue;
            }
            let capture = Capture::new();
            if previous {
                capture.publish("old\n").await.unwrap();
            }
            fs::write(&capture.outside, "outside\n").unwrap();
            let staged = capture.stage("new\n").await.unwrap();
            let published = capture.path(PUBLISHED);
            let temporary = capture.path(TEMPORARY);
            match change {
                "destination appears or is replaced" => {
                    let _ = fs::remove_file(&published);
                    fs::write(&published, "my own notes\n").unwrap();
                }
                "destination becomes a link" => {
                    let _ = fs::remove_file(&published);
                    symlink(&capture.outside, &published).unwrap();
                }
                "destination is edited" => {
                    fs::write(&published, capture.owned("edited by someone\n")).unwrap()
                }
                "temporary file is replaced" => {
                    fs::remove_file(&temporary).unwrap();
                    fs::write(&temporary, "my own notes\n").unwrap();
                }
                _ => fs::write(&temporary, "my own longer notes over ours\n").unwrap(),
            }
            let expected = (capture.read(PUBLISHED), capture.read(TEMPORARY));
            assert!(staged.publish().await.is_err(), "{previous} {change}");
            assert_eq!(capture.read(PUBLISHED), expected.0, "{previous} {change}");
            // Only a temporary file that is still ours is cleaned away.
            let temporary = if change.starts_with("temporary") {
                expected.1
            } else {
                None
            };
            assert_eq!(capture.read(TEMPORARY), temporary, "{previous} {change}");
            assert_eq!(fs::read(&capture.outside).unwrap(), b"outside\n");
        }
    }
}

#[tokio::test]
async fn a_replaced_or_linked_folder_is_never_written_into() {
    let capture = Capture::new();
    let moved = capture.root.join("captures").join("moved");
    let target = capture.target();
    let writer = LocalTranscriptSnapshots::new(capture.root.clone());

    let staged = capture.stage("new\n").await.unwrap();
    fs::rename(&capture.folder, &moved).unwrap();
    fs::create_dir(&capture.folder).unwrap();
    assert!(matches!(
        staged.publish().await,
        Err(TranscriptSnapshotFileError::FolderChanged)
    ));
    assert_eq!(fs::read_dir(&capture.folder).unwrap().count(), 0);
    assert!(!moved.join(PUBLISHED).exists() && !moved.join(TEMPORARY).exists());

    // The earlier answer named the directory that has moved.
    assert!(matches!(
        writer.stage(target.clone(), b"new\n".to_vec()).await,
        Err(TranscriptSnapshotFileError::FolderChanged)
    ));
    fs::remove_dir(&capture.folder).unwrap();
    symlink(&moved, &capture.folder).unwrap();
    assert!(matches!(
        writer.stage(target, b"new\n".to_vec()).await,
        Err(TranscriptSnapshotFileError::FolderChanged)
    ));
    assert_eq!(fs::read_dir(&moved).unwrap().count(), 2);
}

#[tokio::test]
async fn case_aliases_with_valid_headers_are_left_untouched() {
    for name in [PUBLISHED, TEMPORARY] {
        let capture = Capture::new();
        let alias = capture.path(&name.to_ascii_uppercase());
        let contents = capture.owned("notes\n");
        fs::write(&alias, &contents).unwrap();
        assert!(matches!(
            capture.stage("new\n").await,
            Err(TranscriptSnapshotFileError::Occupied)
        ));
        assert_eq!(fs::read(alias).unwrap(), contents);
        assert_eq!(fs::read_dir(&capture.folder).unwrap().count(), 3);
    }
}
