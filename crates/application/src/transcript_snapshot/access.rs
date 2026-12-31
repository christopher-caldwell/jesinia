//! Explicit folder access with a point-in-time snapshot of Current.
use super::{TranscriptSnapshotFileError, TranscriptSnapshotFiles, TranscriptSnapshotTarget};
use crate::{
    LibraryService, PersistenceError, ShowRecordingError,
    recording_folder::{RecordingFolder, RecordingFolderService, ResolveRecordingFolderError},
    recording_work::{
        RecordingAdmissionError, RecordingWorkAdmission, RecordingWorkError,
        RecordingWorkOwnership, finish_recording_work,
    },
    speakers::SpeakerQueries,
    transcript_export::render_jsonl,
    transcripts::{TranscriptAvailability, TranscriptSelection, TranscriptSelectionQueries},
};
use serde::Serialize;
use std::sync::Arc;
use tokio::sync::oneshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderTranscript {
    Snapshot,
    NoCurrent,
    NoText,
}

#[derive(Debug)]
pub struct PreparedRecordingFolder {
    pub recording: RecordingFolder,
    pub transcript: FolderTranscript,
}

#[derive(Debug, thiserror::Error)]
pub enum PrepareRecordingFolderError {
    #[error(transparent)]
    Folder(#[from] ResolveRecordingFolderError),
    #[error(transparent)]
    Admission(#[from] RecordingAdmissionError),
    #[error(transparent)]
    Ownership(#[from] RecordingWorkError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Read(#[from] ShowRecordingError),
    #[error(transparent)]
    File(#[from] TranscriptSnapshotFileError),
    #[error("The current transcript changed while the folder was being prepared. Try again.")]
    Changed,
    #[error("The current transcript selection needs review before it can be written.")]
    Ambiguous,
    #[error("Folder preparation was cancelled.")]
    Cancelled,
    #[error("The transcript snapshot couldn’t be encoded.")]
    Encode(#[from] serde_json::Error),
    #[error("Folder preparation did not finish.")]
    Task(#[from] tokio::task::JoinError),
}

#[derive(Clone)]
pub struct PrepareRecordingFolderService {
    folders: Arc<RecordingFolderService>,
    library: LibraryService,
    selections: Arc<dyn TranscriptSelectionQueries>,
    speakers: Arc<dyn SpeakerQueries>,
    files: Arc<dyn TranscriptSnapshotFiles>,
    admission: RecordingWorkAdmission,
}

#[derive(PartialEq, Eq)]
struct Current {
    selection: TranscriptSelection,
    title: String,
    created_at: String,
    state: FolderTranscript,
    turns: String,
}

impl PrepareRecordingFolderService {
    pub fn new(
        folders: Arc<RecordingFolderService>,
        library: LibraryService,
        selections: Arc<dyn TranscriptSelectionQueries>,
        speakers: Arc<dyn SpeakerQueries>,
        files: Arc<dyn TranscriptSnapshotFiles>,
        ownership: Arc<dyn RecordingWorkOwnership>,
    ) -> Self {
        let admission = folders.work_admission(ownership);
        Self {
            folders,
            library,
            selections,
            speakers,
            files,
            admission,
        }
    }

    /// Call only for an explicit folder action. Dropping the waiter cancels
    /// before publication when observed. Once dispatched, publication finishes
    /// with the lease held, even if the caller has stopped waiting.
    pub async fn prepare(
        &self,
        recording_id: &str,
    ) -> Result<PreparedRecordingFolder, PrepareRecordingFolderError> {
        use PrepareRecordingFolderError::*;
        let lease = self.admission.admit(recording_id).await?;
        let service = self.clone();
        let id = recording_id.to_owned();
        let (remaining, waiter) = oneshot::channel::<()>();
        let result = finish_recording_work(lease, move |lease| async move {
            let recording = service.folders.resolve(&id).await?;
            let current = service.current(&id).await?;
            if remaining.is_closed() {
                return Err(Cancelled);
            }
            let staged = service
                .files
                .stage(
                    TranscriptSnapshotTarget {
                        session: recording.session.clone(),
                        folder: recording.folder.identity,
                    },
                    current.body()?,
                )
                .await?;
            if service.current(&id).await? != current {
                return Err(Changed);
            }
            let checked = service.folders.revalidate(&recording).await?;
            if checked != recording {
                return Err(Changed);
            }
            lease.verify().await?;
            if service.selection(&id).await? != current.selection {
                return Err(Changed);
            }
            if remaining.is_closed() {
                return Err(Cancelled);
            }
            staged.publish().await?;
            Ok(PreparedRecordingFolder {
                recording: checked,
                transcript: current.state,
            })
        })
        .await?;
        drop(waiter);
        result
    }

    async fn selection(
        &self,
        id: &str,
    ) -> Result<TranscriptSelection, PrepareRecordingFolderError> {
        self.selections
            .transcript_selection(id)
            .await?
            .ok_or(PrepareRecordingFolderError::Changed)
    }

    async fn current(&self, id: &str) -> Result<Current, PrepareRecordingFolderError> {
        use PrepareRecordingFolderError::*;
        let selection = self.selection(id).await?;
        if selection.current_ambiguous {
            return Err(Ambiguous);
        }
        let detail = self.library.show(id).await?;
        let profiles = self.speakers.profiles().await?;
        let (mut turns, has_text) = render_jsonl(&detail, &profiles)?;
        if self.selection(id).await? != selection {
            return Err(Changed);
        }
        let state = match selection.current {
            TranscriptAvailability::Absent => FolderTranscript::NoCurrent,
            TranscriptAvailability::HasSegments if has_text => FolderTranscript::Snapshot,
            _ => FolderTranscript::NoText,
        };
        if state != FolderTranscript::Snapshot {
            turns.clear();
        }
        Ok(Current {
            selection,
            title: detail.recording.title().into(),
            created_at: detail.recording.created_at,
            state,
            turns,
        })
    }
}

impl Current {
    fn body(&self) -> Result<Vec<u8>, serde_json::Error> {
        let mut body = serde_json::to_vec(&serde_json::json!({
            "type": "snapshot_info",
            "notice": "Generated by Jesinia on folder access. This file is refreshed by a new folder action and may be replaced or removed by Jesinia.",
            "title": self.title,
            "recorded_at": self.created_at,
            "generated_at": chrono::Utc::now().to_rfc3339(),
            "transcript": self.state,
            "selection_revision": self.selection.revision,
            "correction_sequence": self.selection.correction_sequence,
        }))?;
        body.push(b'\n');
        body.extend_from_slice(self.turns.as_bytes());
        Ok(body)
    }
}
