use super::*;
use crate::{
    cleanup::StorageGate,
    jobs::FileProcessingOwnership,
    models::MODEL_ACCESS_LOCK,
    storage::content_activity::{PLAYBACK_ACCESS_LOCK, validate_marker},
};
use parakeet_application::storage::content::{
    preview::MAX_PREVIEW_PROCESSING_RUNS,
    removal::{
        AcquireAudioRemovalLocksError, AudioPayloadReleaseAccess, AudioPayloadReleaseAction,
        AudioRecoveryFileTarget, AudioRecoveryPayloadObservation, AudioRecoveryReferences,
        AudioReleaseParents, AudioReleaseStagingCheck, AudioRemovalEvidence, AudioRemovalJournal,
        AudioRemovalLeaseKind, AudioRemovalLocking, AudioStageFileError, AudioStagingTarget,
        HeldAudioRemovalLocks,
    },
};
use std::{
    ffi::CString,
    os::fd::{AsRawFd, FromRawFd},
};

#[derive(Clone)]
pub struct LocalAudioRemovalLocking {
    storage: LocalStorageInspection,
}

impl LocalAudioRemovalLocking {
    pub fn new(root: PathBuf, database: PathBuf) -> Self {
        Self {
            storage: LocalStorageInspection { root, database },
        }
    }
}

/// Native action for the shared release service. Only the borrowed, checked
/// access can dispatch a filesystem transfer.
pub struct LocalAudioPayloadRelease;

#[async_trait::async_trait]
impl AudioPayloadReleaseAction for LocalAudioPayloadRelease {
    async fn release(&self, access: AudioPayloadReleaseAccess<'_>) -> Result<(), CapabilityError> {
        access.locks().unlink_reviewed_payload(access).await
    }
}

struct HeldAudioAccess {
    files: Arc<HeldFilesystem>,
    runs: Vec<String>,
}

struct HeldFilesystem {
    anchored: AudioScope,
    scope: OwnedAudioScope,
    markers: Vec<HeldMarker>,
}

mod recovery;
pub(crate) use recovery::{ExactNameTarget, exact_inventory_name, observe_inventory_name};
mod stage;

struct HeldMarker {
    parent: PathBuf,
    name: String,
    file: File,
}

impl HeldMarker {
    fn lock(
        parent: PathBuf,
        name: String,
        directory: &File,
        kind: AudioRemovalLeaseKind,
    ) -> Result<Self, AcquireAudioRemovalLocksError> {
        let leaf = CString::new(name.as_str()).map_err(CapabilityError::new)?;
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                leaf.as_ptr(),
                libc::O_RDWR
                    | libc::O_CREAT
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC
                    | libc::O_NONBLOCK,
                0o600 as libc::c_int,
            )
        };
        if fd < 0 {
            return Err(CapabilityError::new(io::Error::last_os_error()).into());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        validate_marker(&file).map_err(CapabilityError::new)?;
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => Ok(Self { parent, name, file }),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                Err(AcquireAudioRemovalLocksError::Busy(kind))
            }
            Err(error) => Err(CapabilityError::new(error).into()),
        }
    }

    fn still_selected(&self) -> io::Result<bool> {
        let parent = open_directory(&self.parent)?;
        let current = open_file(&parent, &self.name)?;
        validate_marker(&current)?;
        validate_marker(&self.file)?;
        Ok(identity(&current.metadata()?) == identity(&self.file.metadata()?))
    }
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

fn leaf(path: &Path) -> Result<String, CapabilityError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .ok_or_else(|| CapabilityError::message("audio removal lock requires a UTF-8 name"))
}

#[async_trait::async_trait]
impl AudioRemovalLocking for LocalAudioRemovalLocking {
    async fn acquire_audio_removal(
        &self,
        expected: &OwnedAudioScope,
        sorted_run_ids: &[String],
    ) -> Result<Arc<dyn HeldAudioRemovalLocks>, AcquireAudioRemovalLocksError> {
        if sorted_run_ids.len() > MAX_PREVIEW_PROCESSING_RUNS
            || sorted_run_ids.windows(2).any(|pair| pair[0] >= pair[1])
            || sorted_run_ids
                .iter()
                .any(|run| !uuid::Uuid::parse_str(run).is_ok_and(|uuid| uuid.to_string() == *run))
        {
            return Err(CapabilityError::message(
                "audio removal requires a bounded, sorted processing scope",
            )
            .into());
        }
        let storage = self.storage.clone();
        let expected = expected.clone();
        let runs = sorted_run_ids.to_vec();
        let held = tokio::task::spawn_blocking(move || acquire(&storage, expected, runs))
            .await
            .map_err(CapabilityError::new)??;
        Ok(Arc::new(held))
    }
}

fn acquire(
    storage: &LocalStorageInspection,
    expected: OwnedAudioScope,
    runs: Vec<String>,
) -> Result<HeldAudioAccess, AcquireAudioRemovalLocksError> {
    let anchored = AudioScope::new(storage).map_err(CapabilityError::new)?;
    if anchored.review_scope().map_err(CapabilityError::new)? != expected {
        return Err(AcquireAudioRemovalLocksError::ScopeChanged);
    }
    let database = Path::new(&expected.canonical_database);
    let parent = database.parent().ok_or_else(|| {
        CapabilityError::message("audio removal database has no parent directory")
    })?;
    let db_directory = open_directory(parent).map_err(CapabilityError::new)?;
    let storage_gate = StorageGate::for_database(database).map_err(CapabilityError::new)?;
    let gate = HeldMarker::lock(
        parent.into(),
        leaf(storage_gate.lock_path())?,
        &db_directory,
        AudioRemovalLeaseKind::Storage,
    )?;

    let playback = directory(&anchored.root, &["playback"], true).map_err(CapabilityError::new)?;
    let playback = HeldMarker::lock(
        anchored.canonical.join("playback"),
        PLAYBACK_ACCESS_LOCK.into(),
        &playback,
        AudioRemovalLeaseKind::Playback,
    )?;

    let models = directory(&anchored.root, &["models"], true).map_err(CapabilityError::new)?;
    let models = HeldMarker::lock(
        anchored.canonical.join("models"),
        MODEL_ACCESS_LOCK.into(),
        &models,
        AudioRemovalLeaseKind::Models,
    )?;
    let mut markers = vec![gate, playback, models];

    if !runs.is_empty() {
        let processing =
            FileProcessingOwnership::for_database(database).map_err(CapabilityError::new)?;
        let path = processing.lease_directory();
        let directory =
            directory(&db_directory, &[&leaf(path)?], true).map_err(CapabilityError::new)?;
        for id in &runs {
            markers.push(HeldMarker::lock(
                path.into(),
                format!("{id}.lock"),
                &directory,
                AudioRemovalLeaseKind::Processing(id.clone()),
            )?);
        }
    }
    let files = HeldFilesystem {
        anchored,
        scope: expected,
        markers,
    };
    if !files.still_holds_scope().map_err(CapabilityError::new)? {
        return Err(AcquireAudioRemovalLocksError::ScopeChanged);
    }
    Ok(HeldAudioAccess {
        files: Arc::new(files),
        runs,
    })
}

impl HeldFilesystem {
    fn still_holds_scope(&self) -> io::Result<bool> {
        if self.anchored.review_scope()? != self.scope {
            return Ok(false);
        }
        for marker in &self.markers {
            if !marker.still_selected()? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[async_trait::async_trait]
impl ContentAudioInspection for HeldAudioAccess {
    async fn start_content_audio(
        &self,
        targets: Vec<ContentAudioLocator>,
        mode: ContentAudioInspectionMode,
    ) -> Result<Box<dyn ContentAudioScan>, CapabilityError> {
        validate_targets(&targets, mode)?;
        let scope = self.files.anchored.clone();
        let scan = tokio::task::spawn_blocking(move || AudioScan::new(scope, targets, mode))
            .await
            .map_err(CapabilityError::new)??;
        Ok(Box::new(scan))
    }
}

#[async_trait::async_trait]
impl HeldAudioRemovalLocks for HeldAudioAccess {
    fn scope(&self) -> &OwnedAudioScope {
        &self.files.scope
    }

    fn processing_run_ids(&self) -> &[String] {
        &self.runs
    }

    async fn stage_audio(&self, target: AudioStagingTarget<'_>) -> Result<(), AudioStageFileError> {
        stage::stage(self.files.clone(), target).await
    }

    async fn recover_audio_name(
        &self,
        target: AudioRecoveryFileTarget<'_>,
    ) -> Result<i128, CapabilityError> {
        recovery::act(self.files.clone(), target).await
    }

    async fn unlink_reviewed_payload(
        &self,
        access: AudioPayloadReleaseAccess<'_>,
    ) -> Result<(), CapabilityError> {
        recovery::release(self.files.clone(), access).await
    }

    async fn verify_payload_release_names(
        &self,
        journal: &AudioRemovalJournal,
        ordinal: u32,
        staging: AudioReleaseStagingCheck,
    ) -> Result<AudioReleaseParents, CapabilityError> {
        recovery::verify_release_names(self.files.clone(), journal, ordinal, staging).await
    }

    async fn inspect_recovery_payloads(
        &self,
        journal: &AudioRemovalJournal,
        locators: &[ContentAudioLocator],
    ) -> Result<AudioRecoveryPayloadObservation, CapabilityError> {
        recovery::inspect_payloads(self.files.clone(), journal, locators).await
    }

    async fn inspect_recovery_references(
        &self,
        journal: &AudioRemovalJournal,
        references: Vec<ContentAudioReference>,
    ) -> Result<AudioRecoveryReferences, CapabilityError> {
        recovery::inspect_references(self.files.clone(), journal, references).await
    }

    async fn verify_held_targets(
        &self,
        evidence: &AudioRemovalEvidence,
    ) -> Result<bool, CapabilityError> {
        let held = self.files.clone();
        let tracks = evidence.tracks.clone();
        let expected = evidence.scope.clone();
        tokio::task::spawn_blocking(move || -> io::Result<bool> {
            if expected != held.scope || !held.still_holds_scope()? {
                return Ok(false);
            }
            let stable = tracks.iter().all(|track| {
                let Location::Present {
                    canonical,
                    kind: AudioLocatorKind::Direct,
                    stat,
                } = held.anchored.locate(Some(&track.saved_path))
                else {
                    return false;
                };
                canonical == Path::new(&track.saved_path)
                    && stat.key == track.identity
                    && stat.bytes == track.logical_bytes
                    && stat.allocated == track.allocated_bytes
                    && stat.links == 1
                    && stat.modified_ns == track.modified_ns
                    && stat.changed_ns == track.changed_ns
            });
            Ok(stable && held.still_holds_scope()?)
        })
        .await
        .map_err(CapabilityError::new)?
        .map_err(CapabilityError::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::playback_access;

    #[tokio::test]
    async fn removal_uses_the_same_marker_as_native_playback() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let database = root.join("fixture.db");
        fs::write(&database, b"synthetic scope").unwrap();
        let locking = LocalAudioRemovalLocking::new(root.clone(), database);
        let scope = locking.storage.owned_audio_scope().await.unwrap();
        let playback = playback_access(root.join("playback")).await.unwrap();
        assert!(matches!(
            locking.acquire_audio_removal(&scope, &[]).await,
            Err(AcquireAudioRemovalLocksError::Busy(
                AudioRemovalLeaseKind::Playback
            ))
        ));
        drop(playback);
        let held = locking.acquire_audio_removal(&scope, &[]).await.unwrap();
        assert!(matches!(
            locking.acquire_audio_removal(&scope, &[]).await,
            Err(AcquireAudioRemovalLocksError::Busy(
                AudioRemovalLeaseKind::Storage
            ))
        ));
        drop(held);
        let playback = playback_access(root.join("playback")).await.unwrap();
        drop(playback);
    }
}
