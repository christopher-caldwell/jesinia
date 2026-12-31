//! Scoped, read-only source and capture evidence for later removal review.
use super::{audio::*, evidence::ContentFactsRevision, inventory::*};
use crate::{CapabilityError, PersistenceError, capture::CaptureSessionId};
use async_trait::async_trait;
use serde::Serialize;
use std::sync::Arc;

/// Private projection for the selected SQLite recording. The saved folder
/// hint is never used to open a path.
pub struct CaptureInventoryAnchor {
    pub native: Option<CaptureSessionId>,
    pub external: bool,
    pub conflicting: bool,
    pub saved_folder: Option<String>,
}

#[async_trait]
pub trait CaptureInventoryQueries: ContentAudioQueries {
    async fn capture_inventory_anchor(
        &self,
        recording_id: &str,
    ) -> Result<Option<CaptureInventoryAnchor>, PersistenceError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureInventoryStatus {
    Observed,
    Absent,
    Busy,
    External,
    Unattributed,
    Conflicting,
    Changed,
    Uncertain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureArtifactKind {
    Request,
    Manifest,
    Report,
    Transcript,
    Controller,
    Events,
    MicrophoneAudio,
    SystemAudio,
    ManagedAudio,
    ManagedMetadata,
    /// Jesinia's own copy of the transcript in the recording folder.
    TranscriptSnapshot,
}

impl CaptureArtifactKind {
    pub fn is_source_audio(self) -> bool {
        matches!(
            self,
            Self::MicrophoneAudio | Self::SystemAudio | Self::ManagedAudio
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureArtifactState {
    Absent,
    Observed,
    VerifiedSource,
    Unattributed,
    Shared,
    Alias,
    HardLinked,
    Conflicting,
    Changed,
    Malformed,
    ReadLimit,
    Uncertain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureArtifactReview {
    PreserveSourceAudio,
    PreserveSourceMetadata,
    ReviewSourceOwnership,
    ReviewTranscriptCopy,
    ReviewRecoveryEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaptureArtifactObservation {
    pub kind: CaptureArtifactKind,
    pub state: CaptureArtifactState,
    pub review: CaptureArtifactReview,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaptureFilesystemEvidence {
    pub status: CaptureInventoryStatus,
    pub artifacts: Vec<CaptureArtifactObservation>,
    pub unattributed_entries: bool,
    pub directory_limit_reached: bool,
    pub locator_inventory_partial: bool,
    pub unreconciled_source_locators: bool,
    /// Reference walk is diagnostic. External names are never resolved.
    pub reference_walk_complete_within_root: bool,
    pub external_references_uninspected: bool,
    pub transcript_sidecar_observed: bool,
    pub recovery_inputs_observed: bool,
    pub frozen_transcription_request_observed: bool,
}

impl CaptureFilesystemEvidence {
    pub fn with_status(status: CaptureInventoryStatus) -> Self {
        Self {
            status,
            artifacts: Vec::new(),
            unattributed_entries: false,
            directory_limit_reached: false,
            locator_inventory_partial: false,
            unreconciled_source_locators: false,
            reference_walk_complete_within_root: false,
            external_references_uninspected: false,
            transcript_sidecar_observed: false,
            recovery_inputs_observed: false,
            frozen_transcription_request_observed: false,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct RecordingCaptureInventory {
    pub database: ContentRemovalInventory,
    pub capture: CaptureFilesystemEvidence,
}

pub enum CaptureSourceInspectionStart {
    Finished(CaptureFilesystemEvidence),
    Scan(Box<dyn CaptureSourceScan>),
}

pub struct CaptureSourceTarget {
    pub session: CaptureSessionId,
    pub scope: ContentInventoryScope,
    pub saved_folder: Option<String>,
    pub locators: Vec<ContentAudioLocator>,
    pub truncated: bool,
}

#[async_trait]
pub trait CaptureSourceInspection: Send + Sync {
    async fn start_capture_source_inventory(
        &self,
        target: CaptureSourceTarget,
    ) -> Result<CaptureSourceInspectionStart, CapabilityError>;
}

#[async_trait]
pub trait CaptureSourceScan: Send {
    async fn observe_references(
        self: Box<Self>,
        references: Vec<ContentAudioReference>,
    ) -> Result<Box<dyn CaptureSourceScan>, CapabilityError>;

    async fn finish(self: Box<Self>) -> Result<CaptureFilesystemEvidence, CapabilityError>;
}

#[derive(Debug, thiserror::Error)]
pub enum InspectCaptureSourceError {
    #[error(transparent)]
    Database(#[from] InspectContentInventoryError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error("capture evidence could not be inspected")]
    Files,
    #[error("database evidence changed during capture inspection")]
    Stale,
}

pub struct CaptureSourceInventoryService<Q> {
    database: ContentInventoryService,
    queries: Arc<Q>,
    inspection: Arc<dyn CaptureSourceInspection>,
}

impl<Q: CaptureInventoryQueries + ContentInventoryQueries + 'static>
    CaptureSourceInventoryService<Q>
{
    pub fn new(queries: Arc<Q>, inspection: Arc<dyn CaptureSourceInspection>) -> Self {
        Self {
            database: ContentInventoryService::new(queries.clone()),
            queries,
            inspection,
        }
    }

    pub async fn inspect(
        &self,
        recording_id: &str,
        scope: ContentInventoryScope,
    ) -> Result<RecordingCaptureInventory, InspectCaptureSourceError> {
        let database = self.database.inspect_complete(recording_id, scope).await?;
        let observed = database.snapshot.observed_revision;
        let anchor = self.queries.capture_inventory_anchor(recording_id).await?;
        check_revision(
            self.queries.current_content_audio_revision().await?,
            observed,
        )?;
        let anchor = anchor.ok_or(InspectCaptureSourceError::Stale)?;
        let capture = if anchor.external {
            CaptureFilesystemEvidence::with_status(CaptureInventoryStatus::External)
        } else if anchor.conflicting {
            CaptureFilesystemEvidence::with_status(CaptureInventoryStatus::Conflicting)
        } else if let Some(session) = anchor.native {
            self.inspect_native(recording_id, session, scope, anchor.saved_folder, observed)
                .await?
        } else {
            CaptureFilesystemEvidence::with_status(CaptureInventoryStatus::Unattributed)
        };

        // Keep the database inventory's existing unresolved categories.
        // Observing capture does not exhaust all source, sidecar or lease evidence.
        Ok(RecordingCaptureInventory { database, capture })
    }

    async fn inspect_native(
        &self,
        recording_id: &str,
        session: CaptureSessionId,
        scope: ContentInventoryScope,
        saved_folder: Option<String>,
        expected: ContentFactsRevision,
    ) -> Result<CaptureFilesystemEvidence, InspectCaptureSourceError> {
        let ids = [recording_id.to_owned()];
        let ReadContentAudioInventory::Observed(locators) =
            self.queries.content_audio_inventory(&ids, expected).await?
        else {
            return Err(InspectCaptureSourceError::Stale);
        };
        let started = self
            .inspection
            .start_capture_source_inventory(CaptureSourceTarget {
                session,
                scope,
                saved_folder,
                locators: locators.targets,
                truncated: !locators.truncated_recordings.is_empty(),
            })
            .await
            .map_err(|_| InspectCaptureSourceError::Files)?;
        let capture = match started {
            CaptureSourceInspectionStart::Finished(capture) => capture,
            CaptureSourceInspectionStart::Scan(mut scan) => {
                let mut after = None;
                loop {
                    let ReadContentAudioReferences::Observed(batch) = self
                        .queries
                        .content_audio_references(after.as_deref(), expected)
                        .await?
                    else {
                        return Err(InspectCaptureSourceError::Stale);
                    };
                    scan = scan
                        .observe_references(batch.references)
                        .await
                        .map_err(|_| InspectCaptureSourceError::Files)?;
                    let Some(next) = batch.next else { break };
                    after = Some(next);
                }
                scan.finish()
                    .await
                    .map_err(|_| InspectCaptureSourceError::Files)?
            }
        };
        check_revision(
            self.queries.current_content_audio_revision().await?,
            expected,
        )?;
        Ok(capture)
    }
}

fn check_revision(
    actual: ContentFactsRevision,
    expected: ContentFactsRevision,
) -> Result<(), InspectCaptureSourceError> {
    if actual == expected {
        Ok(())
    } else {
        Err(InspectCaptureSourceError::Stale)
    }
}
