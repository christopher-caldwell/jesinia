//! The one folder Jesinia owns for a recording, resolved for showing in Finder
//! or copying its path. Resolving reads only. A recording without such a folder
//! gets a reason, never another folder.
use crate::{
    CapabilityError, LibraryQueries, PersistenceError, capture::CaptureSessionId,
    recording_work::RecordingWorkQueries, storage::content::capture_inventory::*,
};
use async_trait::async_trait;
use jesinia_domain::{AudioTrack, TrackKind};
use std::{path::PathBuf, sync::Arc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecordingFolderUnavailable {
    #[error("This recording is no longer in the library.")]
    NotFound,
    #[error("Content is being removed from this recording.")]
    RemovalInProgress,
    #[error("This recording was imported. Jesinia doesn’t own a folder for it.")]
    Imported,
    #[error("Jesinia keeps no recording folder for this kind of recording.")]
    NotACapture,
    #[error("Some of this recording’s files are outside its folder in this library.")]
    OutsideLibrary,
    #[error("The saved identity of this recording doesn’t match its folder.")]
    IdentityConflict,
    #[error("The recording folder is missing.")]
    FolderMissing,
    #[error("The recording folder is a link or isn’t a folder Jesinia owns.")]
    UnsafeFolder,
    #[error("A file in the recording folder is a link or isn’t a file Jesinia owns.")]
    UnsafeFile,
    #[error("The recording folder has no readable capture details.")]
    Unidentified,
    #[error("This recording’s audio was removed.")]
    AudioRemoved,
    #[error("This recording’s audio is missing.")]
    AudioMissing,
    #[error("The recording changed while its folder was checked. Try again.")]
    Changed,
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveRecordingFolderError {
    #[error(transparent)]
    Unavailable(#[from] RecordingFolderUnavailable),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error("The recording folder couldn’t be checked.")]
    Inspection(#[source] CapabilityError),
}

/// A saved audio file the folder is expected to hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedRecordingAudio {
    pub kind: TrackKind,
    pub path: String,
    pub available: bool,
}

#[derive(Debug, Clone)]
pub struct RecordingFolderTarget {
    pub session: CaptureSessionId,
    pub saved_folder: Option<String>,
    pub audio: Vec<ExpectedRecordingAudio>,
}

/// Which directory was checked, so a later check can tell a replacement apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderIdentity {
    pub device: u64,
    pub inode: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedRecordingFolder {
    pub path: PathBuf,
    pub identity: FolderIdentity,
    pub audio: Vec<TrackKind>,
    pub missing_audio: Vec<TrackKind>,
    /// Names Jesinia doesn't recognize are present. They currently stop
    /// removal review from covering the folder.
    pub unrecognized_entries: bool,
}

#[async_trait]
pub trait RecordingFolderInspection: Send + Sync {
    async fn inspect(
        &self,
        target: RecordingFolderTarget,
    ) -> Result<Result<ObservedRecordingFolder, RecordingFolderUnavailable>, CapabilityError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingFolder {
    pub recording_id: String,
    pub session: CaptureSessionId,
    pub folder: ObservedRecordingFolder,
    /// Audio deliberately removed, so not expected on disk.
    pub removed_audio: Vec<TrackKind>,
}

pub struct RecordingFolderService {
    library: Arc<dyn LibraryQueries>,
    anchors: Arc<dyn CaptureInventoryQueries>,
    removal: Arc<dyn RecordingWorkQueries>,
    inspection: Arc<dyn RecordingFolderInspection>,
}

struct Selection {
    target: RecordingFolderTarget,
    removed: Vec<TrackKind>,
}

impl RecordingFolderService {
    pub fn new(
        library: Arc<dyn LibraryQueries>,
        anchors: Arc<dyn CaptureInventoryQueries>,
        removal: Arc<dyn RecordingWorkQueries>,
        inspection: Arc<dyn RecordingFolderInspection>,
    ) -> Self {
        Self {
            library,
            anchors,
            removal,
            inspection,
        }
    }

    pub(crate) fn work_admission(
        &self,
        ownership: Arc<dyn crate::recording_work::RecordingWorkOwnership>,
    ) -> crate::recording_work::RecordingWorkAdmission {
        crate::recording_work::RecordingWorkAdmission::new(ownership, self.removal.clone())
    }

    pub async fn resolve(
        &self,
        recording_id: &str,
    ) -> Result<RecordingFolder, ResolveRecordingFolderError> {
        let selection = self.selection(recording_id).await?;
        let target = selection.target;
        let expected = (
            target.session.clone(),
            target.saved_folder.clone(),
            target.audio.clone(),
        );
        let folder = self
            .inspection
            .inspect(target)
            .await
            .map_err(ResolveRecordingFolderError::Inspection)??;
        // The library may have changed while the files were read.
        let after = self.selection(recording_id).await?;
        if (
            after.target.session,
            after.target.saved_folder,
            after.target.audio,
        ) != expected
            || after.removed != selection.removed
        {
            return Err(RecordingFolderUnavailable::Changed.into());
        }
        Ok(RecordingFolder {
            recording_id: recording_id.to_owned(),
            session: expected.0,
            folder,
            removed_audio: selection.removed,
        })
    }

    /// Check again just before acting on an earlier answer. A different
    /// directory at the same place is refused.
    pub async fn revalidate(
        &self,
        earlier: &RecordingFolder,
    ) -> Result<RecordingFolder, ResolveRecordingFolderError> {
        let current = self.resolve(&earlier.recording_id).await?;
        if current.session != earlier.session
            || current.folder.path != earlier.folder.path
            || current.folder.identity != earlier.folder.identity
        {
            return Err(RecordingFolderUnavailable::Changed.into());
        }
        Ok(current)
    }

    async fn selection(&self, id: &str) -> Result<Selection, ResolveRecordingFolderError> {
        use RecordingFolderUnavailable::*;
        let detail = self.library.detail(id).await?.ok_or(NotFound)?;
        let anchor = self
            .anchors
            .capture_inventory_anchor(id)
            .await?
            .ok_or(NotFound)?;
        if self.removal.recording_work_blocked(id).await? {
            return Err(RemovalInProgress.into());
        }
        if anchor.external {
            return Err(Imported.into());
        }
        if anchor.conflicting {
            return Err(IdentityConflict.into());
        }
        let session = anchor.native.ok_or(NotACapture)?;
        let (mut removed, mut kept): (Vec<&AudioTrack>, Vec<&AudioTrack>) = detail
            .tracks
            .iter()
            .partition(|track| track.intentional_removal_plan_id().is_some());
        // Saved order follows track IDs, which differ between recordings.
        for tracks in [&mut removed, &mut kept] {
            tracks.sort_by_key(|track| track.kind.clone() as u8);
        }
        if kept.is_empty() {
            return Err(if removed.is_empty() {
                AudioMissing
            } else {
                AudioRemoved
            }
            .into());
        }
        Ok(Selection {
            target: RecordingFolderTarget {
                session,
                saved_folder: anchor.saved_folder,
                audio: kept
                    .into_iter()
                    .map(|track| ExpectedRecordingAudio {
                        kind: track.kind.clone(),
                        path: track.path.clone(),
                        available: track.available,
                    })
                    .collect(),
            },
            removed: removed
                .into_iter()
                .map(|track| track.kind.clone())
                .collect(),
        })
    }
}
