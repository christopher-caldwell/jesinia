//! Existing read-only leases and anchored exact review of library-owned names.
use super::{
    content_activity::{PLAYBACK_ACCESS_LOCK, validate_marker},
    content_audio::{ExactNameTarget, exact_inventory_name, matches_managed_layout},
};
use crate::{
    cleanup::{
        StorageGate,
        observation::{open_root, optional},
        open_file,
    },
    models::MODEL_ACCESS_LOCK,
    native::{inspect_exact_capture, maintenance_capture_available},
    recording_work::LocalRecordingWorkOwnership,
};
use parakeet_application::{
    CapabilityError,
    recording_work::{
        RecordingWorkAccess, RecordingWorkError, RecordingWorkLease, RecordingWorkOwnership,
    },
    storage::content::{
        artifact_inventory::{ArtifactNameState, LedgerPhase},
        audio::AudioPhysicalKey,
        exact_files::*,
        inventory::ContentInventoryScope,
        removal::{AudioRecoveryState, AudioRemovalJournal, OwnedAudioScope},
        removal_review::ContentRemovalReviewOwnership,
    },
};
use std::{
    fs::File,
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub struct LocalExactOwnedFileInspection {
    pub root: PathBuf,
    pub database: PathBuf,
}

impl LocalExactOwnedFileInspection {
    /// Automatic expiry uses only an already published capture session. A new
    /// session gets its own directory and must be able to start during review.
    pub fn for_automatic_retention(&self) -> Arc<dyn ExactOwnedFileInspection> {
        Arc::new(AutomaticExactInspection(self.clone()))
    }

    fn open_selected(&self, scope: &OwnedAudioScope) -> Result<(File, File), ExactFileGuardError> {
        let changed = ExactFileGuardError::ScopeChanged;
        if self.root != Path::new(&scope.canonical_root)
            || self.database != Path::new(&scope.canonical_database)
        {
            return Err(changed);
        }
        let root = open_root(&self.root).map_err(|_| ExactFileGuardError::ScopeChanged)?;
        let parent = self
            .database
            .parent()
            .ok_or(ExactFileGuardError::ScopeChanged)?;
        let parent = open_root(parent).map_err(|_| ExactFileGuardError::ScopeChanged)?;
        let name = self
            .database
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(ExactFileGuardError::ScopeChanged)?;
        let database = open_file(&parent, name).map_err(|_| ExactFileGuardError::ScopeChanged)?;
        if key(&root).map_err(|_| ExactFileGuardError::ScopeChanged)? != scope.root_identity
            || !database.metadata().is_ok_and(|meta| meta.is_file())
            || key(&database).map_err(|_| ExactFileGuardError::ScopeChanged)?
                != scope.database_identity
        {
            return Err(ExactFileGuardError::ScopeChanged);
        }
        Ok((root, parent))
    }
}

#[async_trait::async_trait]
impl RecordingWorkOwnership for LocalExactOwnedFileInspection {
    async fn try_acquire(
        &self,
        recording_id: &str,
        access: RecordingWorkAccess,
    ) -> Result<Option<Box<dyn RecordingWorkLease>>, RecordingWorkError> {
        LocalRecordingWorkOwnership::new(&self.database)
            .try_acquire(recording_id, access)
            .await
    }
}

#[async_trait::async_trait]
impl ContentRemovalReviewOwnership for LocalExactOwnedFileInspection {
    async fn current_library(&self, scope: &OwnedAudioScope) -> Result<bool, ExactFileGuardError> {
        let selected = self.clone();
        let scope = scope.clone();
        tokio::task::spawn_blocking(move || match selected.open_selected(&scope) {
            Ok(_) => Ok(true),
            Err(ExactFileGuardError::ScopeChanged) => Ok(false),
            Err(error) => Err(error),
        })
        .await
        .map_err(|_| ExactFileGuardError::Files)?
    }

    async fn provision_storage_marker(
        &self,
        scope: &OwnedAudioScope,
    ) -> Result<(), ExactFileGuardError> {
        use rustix::fs::{Mode, OFlags, openat};
        let selected = self.clone();
        let scope = scope.clone();
        tokio::task::spawn_blocking(move || {
            use ExactFileGuardError::*;
            let (_, parent) = selected.open_selected(&scope)?;
            let gate = StorageGate::for_database(&selected.database).map_err(|_| ScopeChanged)?;
            let path = gate.lock_path();
            if path.parent() != selected.database.parent() {
                return Err(ScopeChanged);
            }
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or(ScopeChanged)?;
            let flags =
                OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            match openat(&parent, name, flags, Mode::RUSR | Mode::WUSR) {
                Ok(file) => {
                    let file = File::from(file);
                    validate_owned_marker(&file).map_err(|_| UncertainOwnership)?;
                    file.sync_all()
                        .and_then(|()| parent.sync_all())
                        .map_err(|_| Files)?;
                }
                Err(rustix::io::Errno::EXIST) => {
                    let file = open_file(&parent, name).map_err(|_| UncertainOwnership)?;
                    validate_owned_marker(&file).map_err(|_| UncertainOwnership)?;
                }
                Err(_) => return Err(UncertainOwnership),
            }
            selected.open_selected(&scope)?;
            Ok(())
        })
        .await
        .map_err(|_| ExactFileGuardError::Files)?
    }
}

#[async_trait::async_trait]
impl ExactOwnedFileInspection for LocalExactOwnedFileInspection {
    async fn acquire(
        &self,
        expected: &OwnedAudioScope,
    ) -> Result<Box<dyn ExactOwnedFileAccess>, ExactFileGuardError> {
        acquire(self.clone(), expected.clone(), false).await
    }
}

struct AutomaticExactInspection(LocalExactOwnedFileInspection);

#[async_trait::async_trait]
impl ExactOwnedFileInspection for AutomaticExactInspection {
    async fn acquire(
        &self,
        expected: &OwnedAudioScope,
    ) -> Result<Box<dyn ExactOwnedFileAccess>, ExactFileGuardError> {
        acquire(self.0.clone(), expected.clone(), true).await
    }
}

async fn acquire(
    selected: LocalExactOwnedFileInspection,
    expected: OwnedAudioScope,
    automatic: bool,
) -> Result<Box<dyn ExactOwnedFileAccess>, ExactFileGuardError> {
    let access =
        tokio::task::spawn_blocking(move || GuardedFiles::open(selected, expected, automatic))
            .await
            .map_err(|_| ExactFileGuardError::Files)??;
    Ok(Box::new(LocalExactAccess(Arc::new(access))))
}

mod managed;
mod processing;
mod references;
mod transcript_erase;

struct LocalExactAccess(Arc<GuardedFiles>);

struct GuardedFiles {
    root: File,
    scope: OwnedAudioScope,
    markers: Vec<ExistingMarker>,
    capture_marker_present: bool,
    automatic: bool,
    managed: Mutex<Option<ExistingMarker>>,
}

struct ExistingMarker {
    parent: PathBuf,
    name: String,
    held: Option<File>,
}

impl ExistingMarker {
    fn observe(path: PathBuf) -> Result<Self, ExactFileGuardError> {
        Self::open(path, None, false)
    }

    fn acquire(path: PathBuf, shared: bool, required: bool) -> Result<Self, ExactFileGuardError> {
        Self::open(path, Some(shared), required)
    }

    fn open(
        path: PathBuf,
        shared: Option<bool>,
        required: bool,
    ) -> Result<Self, ExactFileGuardError> {
        use ExactFileGuardError::*;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(UncertainOwnership)?
            .to_owned();
        let parent = path.parent().ok_or(UncertainOwnership)?.to_owned();
        let held = marker(&parent, &name).map_err(|_| UncertainOwnership)?;
        if let (Some(file), Some(shared)) = (&held, shared) {
            let outcome = if shared {
                fs2::FileExt::try_lock_shared(file)
            } else {
                fs2::FileExt::try_lock_exclusive(file)
            };
            match outcome {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(Busy),
                Err(_) => return Err(UncertainOwnership),
            }
        } else if required {
            return Err(UncertainOwnership);
        }
        Ok(Self { parent, name, held })
    }

    fn unchanged(&self) -> io::Result<bool> {
        Ok(match (marker(&self.parent, &self.name)?, &self.held) {
            (Some(current), Some(held)) => key(&current)? == key(held)?,
            (None, None) => true,
            _ => false,
        })
    }
}

impl Drop for ExistingMarker {
    fn drop(&mut self) {
        if let Some(file) = &self.held {
            let _ = fs2::FileExt::unlock(file);
        }
    }
}

fn marker(parent: &Path, name: &str) -> io::Result<Option<File>> {
    let Some(directory) = optional(open_root(parent))? else {
        return Ok(None);
    };
    let Some(file) = optional(open_file(&directory, name))? else {
        return Ok(None);
    };
    validate_owned_marker(&file)?;
    Ok(Some(file))
}

fn validate_owned_marker(file: &File) -> io::Result<()> {
    validate_marker(file)?;
    if file.metadata()?.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other("ownership marker has a different owner"));
    }
    Ok(())
}

fn key(file: &File) -> io::Result<AudioPhysicalKey> {
    let meta = file.metadata()?;
    Ok(AudioPhysicalKey {
        device: meta.dev(),
        inode: meta.ino(),
    })
}

fn database_key(path: &Path) -> io::Result<AudioPhysicalKey> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("invalid library database"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("invalid library database name"))?;
    let file = open_file(&open_root(parent)?, name)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("invalid library database file"));
    }
    key(&file)
}

impl GuardedFiles {
    fn open(
        selected: LocalExactOwnedFileInspection,
        scope: OwnedAudioScope,
        automatic: bool,
    ) -> Result<Self, ExactFileGuardError> {
        use ExactFileGuardError::*;
        let (root, _) = selected.open_selected(&scope)?;
        let gate = StorageGate::for_database(&selected.database).map_err(|_| ScopeChanged)?;
        let capture_path = selected.root.join("capture.lock");
        if automatic
            && !maintenance_capture_available(&selected.root).map_err(|_| UncertainOwnership)?
        {
            return Err(Busy);
        }
        let markers = vec![
            ExistingMarker::acquire(gate.lock_path().to_owned(), false, true)?,
            ExistingMarker::acquire(
                selected.root.join("playback").join(PLAYBACK_ACCESS_LOCK),
                false,
                false,
            )?,
            ExistingMarker::acquire(
                selected.root.join("models").join(MODEL_ACCESS_LOCK),
                false,
                false,
            )?,
            if automatic {
                ExistingMarker::observe(capture_path)?
            } else {
                ExistingMarker::acquire(capture_path, true, false)?
            },
        ];
        let capture_marker_present = markers.last().is_some_and(|marker| marker.held.is_some());
        let held = Self {
            root,
            scope,
            markers,
            capture_marker_present,
            automatic,
            managed: Mutex::new(None),
        };
        if !held.unchanged().map_err(|_| ScopeChanged)? {
            return Err(ScopeChanged);
        }
        Ok(held)
    }

    fn unchanged(&self) -> io::Result<bool> {
        if key(&open_root(Path::new(&self.scope.canonical_root))?)? != self.scope.root_identity
            || database_key(Path::new(&self.scope.canonical_database))?
                != self.scope.database_identity
        {
            return Ok(false);
        }
        if self.automatic && !maintenance_capture_available(Path::new(&self.scope.canonical_root))?
        {
            return Ok(false);
        }
        for marker in &self.markers {
            if !marker.unchanged()? {
                return Ok(false);
            }
        }
        if let Some(marker) = self
            .managed
            .lock()
            .map_err(|_| io::Error::other("managed media guard unavailable"))?
            .as_ref()
            && !marker.unchanged()?
        {
            return Ok(false);
        }
        Ok(true)
    }

    fn check(&self) -> Result<(), CapabilityError> {
        if self.unchanged().map_err(CapabilityError::new)? {
            Ok(())
        } else {
            Err(CapabilityError::message(
                "selected root or ownership guard changed, or capture is active",
            ))
        }
    }

    fn journal_names(
        &self,
        journal: &AudioRemovalJournal,
        input: &ExactCaptureInput,
        pass: ExactFilePass,
    ) -> Vec<ExactRecoveryObservation> {
        use ArtifactNameState::*;
        let scope_valid = journal.evidence.scope == self.scope
            && uuid::Uuid::parse_str(&journal.evidence.id)
                .is_ok_and(|id| id.to_string() == journal.evidence.id);
        let phase = if journal.released_at_ms.is_some() {
            LedgerPhase::Released
        } else if journal.restored_at_ms.is_some() {
            LedgerPhase::Restored
        } else if journal.settled_at_ms.is_some() {
            LedgerPhase::Settled
        } else if journal.restoring_at_ms.is_some() {
            LedgerPhase::Restoring
        } else if journal
            .entries
            .iter()
            .any(|entry| entry.state == AudioRecoveryState::NeedsAttention)
        {
            LedgerPhase::NeedsAttention
        } else {
            LedgerPhase::Live
        };
        let unsupported = || ExactNameObservation {
            state: Unsafe,
            metadata_stamp: [0; 32],
            verified: None,
            absent: None,
        };
        let root = Path::new(&self.scope.canonical_root);
        journal
            .entries
            .iter()
            .zip(&journal.evidence.tracks)
            .map(|(entry, track)| {
                let release = journal
                    .payload_releases
                    .iter()
                    .find(|release| release.ordinal == entry.ordinal);
                let original = Path::new(&track.saved_path)
                    .strip_prefix(root)
                    .ok()
                    .filter(|relative| {
                        input.locators_proven
                            && input.audio.truncated_recordings.is_empty()
                            && (!relative.starts_with("captures") || self.capture_marker_present)
                            && input.audio.targets.iter().any(|locator| {
                                locator.reference.track_id == track.track_id
                                    && locator.reference.recording_id
                                        == journal.evidence.recording_id
                                    && matches_managed_layout(locator, relative)
                            })
                    })
                    .and_then(Path::to_str);
                let inspect = |relative, private, expected_parent| {
                    exact_inventory_name(
                        &self.root,
                        self.scope.root_identity,
                        ExactNameTarget {
                            relative,
                            private,
                            expected_parent,
                            pass,
                        },
                        |_, meta| {
                            if meta.dev() != track.identity.device
                                || meta.ino() != track.identity.inode
                            {
                                return Err(Conflict);
                            }
                            let modified = i128::from(meta.mtime()) * 1_000_000_000
                                + i128::from(meta.mtime_nsec());
                            if meta.len() != track.logical_bytes || modified != track.modified_ns {
                                return Err(Changed);
                            }
                            Ok(Some(track.sha256.as_str()))
                        },
                    )
                };
                let original = if scope_valid {
                    original.map_or_else(unsupported, |path| {
                        inspect(path, false, release.map(|release| release.parents.original))
                    })
                } else {
                    unsupported()
                };
                let staged = if scope_valid
                    && entry.staging_relative_path
                        == AudioRemovalJournal::staging_path(&journal.evidence.id, entry.ordinal)
                {
                    inspect(
                        &entry.staging_relative_path,
                        true,
                        release.map(|release| release.parents.staging),
                    )
                } else {
                    unsupported()
                };
                let consistent = match (&original.state, &staged.state) {
                    (Verified, Absent) => {
                        matches!(phase, LedgerPhase::Restored | LedgerPhase::Restoring)
                            || (phase == LedgerPhase::Live
                                && entry.state == AudioRecoveryState::Pending)
                    }
                    (Absent, Verified) => {
                        matches!(phase, LedgerPhase::Settled | LedgerPhase::Restoring)
                            || (phase == LedgerPhase::Live
                                && entry.state == AudioRecoveryState::Staged)
                    }
                    (Absent, Absent) => release.is_some_and(|release| release.completion.is_some()),
                    _ => false,
                };
                ExactRecoveryObservation {
                    phase,
                    original,
                    staged,
                    consistent,
                }
            })
            .collect()
    }
}

#[async_trait::async_trait]
impl ExactOwnedFileAccess for LocalExactAccess {
    async fn capture(
        &self,
        input: Arc<ExactCaptureInput>,
        scope: ContentInventoryScope,
        pass: ExactFilePass,
    ) -> Result<ExactCaptureObservation, CapabilityError> {
        let held = self.0.clone();
        tokio::task::spawn_blocking(move || {
            held.check()?;
            if held.automatic
                && (scope != ContentInventoryScope::TranscriptOnly || input.anchor.native.is_none())
            {
                return Err(CapabilityError::message(
                    "automatic review requires a published native transcript",
                ));
            }
            let observed = if input.anchor.native.is_none()
                && !input.anchor.external
                && !input.anchor.conflicting
                && input
                    .audio
                    .targets
                    .first()
                    .is_some_and(|track| track.source_kind == "youtube")
            {
                held.managed_source(&input, scope, pass)
            } else {
                inspect_exact_capture(
                    &held.root,
                    &held.scope,
                    held.capture_marker_present,
                    &input,
                    scope,
                    pass,
                )
            };
            held.check()?;
            observed
        })
        .await
        .map_err(CapabilityError::new)?
    }

    async fn journal(
        &self,
        journal: AudioRemovalJournal,
        input: Arc<ExactCaptureInput>,
        pass: ExactFilePass,
    ) -> Result<Vec<ExactRecoveryObservation>, CapabilityError> {
        let held = self.0.clone();
        tokio::task::spawn_blocking(move || {
            held.check()?;
            let result = held.journal_names(&journal, &input, pass);
            held.check()?;
            Ok(result)
        })
        .await
        .map_err(CapabilityError::new)?
    }

    async fn processing(
        &self,
        input: ExactProcessingInput,
        pass: ExactFilePass,
    ) -> Result<ExactProcessingObservation, CapabilityError> {
        let held = self.0.clone();
        tokio::task::spawn_blocking(move || {
            held.check()?;
            let result = held.processing_names(input, pass)?;
            held.check()?;
            Ok(result)
        })
        .await
        .map_err(CapabilityError::new)?
    }

    async fn scratch(
        &self,
        input: ExactScratchInput,
        pass: ExactFilePass,
    ) -> Result<ExactScratchObservation, CapabilityError> {
        let held = self.0.clone();
        tokio::task::spawn_blocking(move || {
            held.check()?;
            let result = held.scratch_names(input, pass)?;
            held.check()?;
            Ok(result)
        })
        .await
        .map_err(CapabilityError::new)?
    }

    async fn verify_scope_held(&self) -> Result<bool, CapabilityError> {
        let held = self.0.clone();
        tokio::task::spawn_blocking(move || held.unchanged().map_err(CapabilityError::new))
            .await
            .map_err(CapabilityError::new)?
    }

    async fn verify_transcript_files(
        &self,
        names: &[VerifiedOwnedName],
        may_be_absent: bool,
    ) -> Result<(), CapabilityError> {
        self.check_transcript_names(names.to_vec(), may_be_absent)
            .await
    }

    async fn erase_transcript_files(
        &self,
        names: Vec<VerifiedOwnedName>,
        absent: Vec<AbsentOwnedName>,
    ) -> Result<(), CapabilityError> {
        self.unlink_transcript_names(names, absent).await
    }

    async fn reference_names(
        &self,
        kind: ExactReferenceKind,
        claims: &[ExactSavedReference],
    ) -> Result<Vec<Option<ExactReferenceName>>, CapabilityError> {
        let held = self.0.clone();
        let paths: Vec<_> = claims.iter().map(|claim| claim.path.clone()).collect();
        tokio::task::spawn_blocking(move || {
            held.check()?;
            let observed = paths
                .iter()
                .map(|path| {
                    path.as_deref()
                        .and_then(|path| references::inspect(&held.scope, kind, path))
                })
                .collect();
            held.check()?;
            Ok(observed)
        })
        .await
        .map_err(CapabilityError::new)?
    }
}
