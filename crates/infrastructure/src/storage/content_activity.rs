//! Read-only probes of the existing library's cooperating work owners.
use crate::{
    cleanup::{StorageGate, directory, open_file},
    jobs::FileProcessingOwnership,
    models::MODEL_ACCESS_LOCK,
};
use parakeet_application::{
    CapabilityError,
    storage::content::{evidence::MAX_CONTENT_FACTS_PAGE, preview::*},
};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(super) const PLAYBACK_ACCESS_LOCK: &str = ".source-use.lock";

pub(crate) struct PlaybackAccess(File);

impl Drop for PlaybackAccess {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

pub(crate) async fn playback_access(root: PathBuf) -> Result<PlaybackAccess, CapabilityError> {
    // Creation belongs to actual playback. The preview only opens a marker
    // that already exists, regardless of which surface started playback.
    tokio::task::spawn_blocking(move || -> io::Result<_> {
        fs::create_dir_all(&root)?;
        if !fs::symlink_metadata(&root)?.is_dir() {
            return Err(io::Error::other(
                "playback directory must be an ordinary directory",
            ));
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(root.join(PLAYBACK_ACCESS_LOCK))?;
        validate_marker(&file)?;
        fs2::FileExt::lock_shared(&file)?;
        Ok(PlaybackAccess(file))
    })
    .await
    .map_err(CapabilityError::new)?
    .map_err(CapabilityError::new)
}

#[derive(Debug, Clone)]
pub struct LocalContentActivity {
    pub root: PathBuf,
    pub database: PathBuf,
}

#[async_trait::async_trait]
impl ContentActivityInspection for LocalContentActivity {
    async fn observe_content_activity(
        &self,
        subjects: &[ContentActivitySubject],
        check_playback: bool,
    ) -> Result<ContentActivityObservation, CapabilityError> {
        if subjects.len() > MAX_CONTENT_FACTS_PAGE as usize
            || subjects
                .iter()
                .any(|subject| subject.processing_run_ids.len() > MAX_PREVIEW_PROCESSING_RUNS)
        {
            return Err(CapabilityError::message(
                "content activity scope exceeds its bound",
            ));
        }
        let runs: Vec<_> = subjects
            .iter()
            .map(|subject| {
                (
                    subject.recording_id.clone(),
                    subject.processing_run_ids.clone(),
                )
            })
            .collect();
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.observe(runs, check_playback))
            .await
            .map_err(CapabilityError::new)?
            .map_err(CapabilityError::new)
    }
}

impl LocalContentActivity {
    fn observe(
        &self,
        subjects: Vec<(String, Vec<String>)>,
        check_playback: bool,
    ) -> io::Result<ContentActivityObservation> {
        let root = open_directory(&self.root.canonicalize()?)?;
        let playback = if check_playback {
            probe_subdir(&root, "playback", PLAYBACK_ACCESS_LOCK)
        } else {
            ContentActivityState::Idle
        };
        let models = probe_subdir(&root, "models", MODEL_ACCESS_LOCK);
        let storage_gate = StorageGate::for_database(&self.database)?;
        let storage_path = storage_gate.lock_path();
        let storage = match (
            storage_path.parent(),
            storage_path.file_name().and_then(|name| name.to_str()),
        ) {
            (Some(parent), Some(name)) => probe_marker(&open_directory(parent), name, false),
            _ => ContentActivityState::Unknown,
        };
        let processing = if subjects.iter().all(|(_, runs)| runs.is_empty()) {
            subjects
                .into_iter()
                .map(|(id, _)| (id, ContentActivityState::Idle))
                .collect()
        } else {
            let processing_scope = FileProcessingOwnership::for_database(&self.database)?;
            let leases = open_directory(processing_scope.lease_directory());
            subjects
                .into_iter()
                .map(|(id, runs)| (id, processing_state(&leases, &runs)))
                .collect()
        };
        Ok(ContentActivityObservation {
            processing,
            playback,
            models,
            storage,
        })
    }
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

pub(super) fn validate_marker(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::other(
            "activity marker is not a single-link regular file",
        ));
    }
    Ok(())
}

fn probe_subdir(root: &File, name: &str, marker: &str) -> ContentActivityState {
    probe_marker(&directory(root, &[name], false), marker, true)
}

pub(super) fn probe_marker(
    parent: &io::Result<File>,
    marker: &str,
    exclusive: bool,
) -> ContentActivityState {
    use ContentActivityState::*;
    let directory = match parent {
        Ok(directory) => directory,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Idle,
        Err(_) => return Unknown,
    };
    let file = match open_file(directory, marker) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Idle,
        Err(_) => return Unknown,
    };
    if validate_marker(&file).is_err() {
        return Unknown;
    }
    let lock = if exclusive {
        fs2::FileExt::try_lock_exclusive(&file)
    } else {
        fs2::FileExt::try_lock_shared(&file)
    };
    match lock {
        Ok(()) => {
            // Reject replacement of the marker while inspecting it.
            let identity = |meta: &fs::Metadata| (meta.dev(), meta.ino());
            let stable = file
                .metadata()
                .ok()
                .zip(
                    open_file(directory, marker)
                        .and_then(|current| {
                            validate_marker(&current)?;
                            current.metadata()
                        })
                        .ok(),
                )
                .is_some_and(|(before, after)| identity(&before) == identity(&after));
            if fs2::FileExt::unlock(&file).is_ok() && stable {
                Idle
            } else {
                Unknown
            }
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Active,
        Err(_) => Unknown,
    }
}

fn processing_state(parent: &io::Result<File>, runs: &[String]) -> ContentActivityState {
    use ContentActivityState::*;
    let mut state = Idle;
    for run in runs {
        let observed = match uuid::Uuid::parse_str(run) {
            Ok(id) => probe_marker(parent, &format!("{id}.lock"), true),
            Err(_) => Unknown,
        };
        match observed {
            Active => return Active,
            Unknown => state = Unknown,
            Idle => {}
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn playback_guard_is_visible_to_read_only_activity_inspection() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("fixture.db");
        fs::write(&database, b"synthetic ownership scope").unwrap();
        let activity = LocalContentActivity {
            root: root.path().into(),
            database,
        };
        let playback = root.path().join("playback");
        let before = activity.observe_content_activity(&[], true).await.unwrap();
        assert_eq!(before.playback, ContentActivityState::Idle);
        assert!(!playback.exists());

        let first = playback_access(playback.clone()).await.unwrap();
        let second = playback_access(playback.clone()).await.unwrap();
        assert_eq!(
            activity
                .observe_content_activity(&[], true)
                .await
                .unwrap()
                .playback,
            ContentActivityState::Active
        );
        drop(first);
        assert_eq!(
            activity
                .observe_content_activity(&[], true)
                .await
                .unwrap()
                .playback,
            ContentActivityState::Active
        );
        drop(second);
        assert_eq!(
            activity
                .observe_content_activity(&[], true)
                .await
                .unwrap()
                .playback,
            ContentActivityState::Idle
        );
    }
}
