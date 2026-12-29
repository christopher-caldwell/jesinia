//! Diagnostic inventory of retained processing evidence for one recording.
use super::{
    audio::{ContentAudioReference, ReadContentAudioReferences},
    capture_inventory::{
        CaptureInventoryQueries, CaptureSourceInspection, CaptureSourceInventoryService,
        InspectCaptureSourceError, RecordingCaptureInventory,
    },
    evidence::ContentFactsRevision,
    inventory::{ContentInventoryQueries, ContentInventoryScope},
};
use crate::{CapabilityError, PersistenceError};
use async_trait::async_trait;
use serde::Serialize;
use std::{collections::BTreeMap, sync::Arc};

pub const PROCESSING_INVENTORY_BATCH: usize = 64;

/// Bounded projection, internal to inspection. Paths and result bodies stay out.
#[derive(Debug, Clone)]
pub struct ProcessingArtifactRun {
    pub id: String,
    pub active: bool,
    pub configuration: ProcessingConfigurationEvidence,
    pub model: Option<String>,
    pub recording_id: String,
    pub track_id: Option<String>,
    pub has_result: bool,
    pub has_raw_result: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessingConfigurationEvidence {
    Absent,
    LegacyOrUnbound,
    BoundRequest,
    Conflicting,
}

#[async_trait]
pub trait ProcessingInventoryQueries: CaptureInventoryQueries {
    /// None denotes stale evidence.
    async fn processing_inventory_runs(
        &self,
        recording_id: &str,
        after: Option<&str>,
        expected: ContentFactsRevision,
    ) -> Result<Option<Vec<ProcessingArtifactRun>>, PersistenceError>;

    /// Count source locator references into exact run directories of this recording.
    /// Duplicate IDs represent distinct saved references.
    async fn count_processing_source_references(
        &self,
        recording_id: &str,
        run_ids: &[String],
        expected: ContentFactsRevision,
    ) -> Result<Option<u64>, PersistenceError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessingArtifactKind {
    Request,
    DecodedAudio,
    WhisperChunk,
    ParakeetChunk,
    IncompleteArtifact,
    UnattributedEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessingArtifactState {
    Observed,
    PotentialReplay,
    Absent,
    Shared,
    Conflicting,
    Uncertain,
    Changed,
    Malformed,
    ReadLimit,
}

#[derive(Debug, Default, Serialize)]
pub struct ProcessingFilesystemEvidence {
    pub runs: u64,
    pub runs_with_absent_directory: u64,
    pub active_runs: u64,
    pub uncertain_runs: u64,
    pub configurations: BTreeMap<ProcessingConfigurationEvidence, u64>,
    pub database_results: u64,
    pub database_raw_results: u64,
    pub artifacts: BTreeMap<ProcessingArtifactKind, BTreeMap<ProcessingArtifactState, u64>>,
    pub potential_transcript_copy: bool,
    pub source_locator_conflicts: u64,
    pub uninspected_source_references: bool,
    pub changed_during_inspection: bool,
}

#[derive(Debug, Serialize)]
pub struct RecordingProcessingInventory {
    pub recording: RecordingCaptureInventory,
    pub processing: ProcessingFilesystemEvidence,
}

#[async_trait]
pub trait ProcessingArtifactInspection: Send + Sync {
    async fn start_processing_inventory(
        &self,
    ) -> Result<Box<dyn ProcessingArtifactScan>, CapabilityError>;
}

pub struct ProcessingSourceReferences {
    pub run_ids: Vec<String>,
    pub partial: bool,
}

#[async_trait]
pub trait ProcessingArtifactScan: Send {
    async fn observe_runs(
        &mut self,
        runs: Vec<ProcessingArtifactRun>,
        recheck: bool,
    ) -> Result<(), CapabilityError>;

    async fn processing_source_references(
        &mut self,
        references: Vec<ContentAudioReference>,
    ) -> Result<ProcessingSourceReferences, CapabilityError>;

    async fn finish(self: Box<Self>) -> Result<ProcessingFilesystemEvidence, CapabilityError>;
}

#[derive(Debug, thiserror::Error)]
pub enum InspectProcessingArtifactsError {
    #[error(transparent)]
    Recording(#[from] InspectCaptureSourceError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error("processing artifact evidence could not be inspected")]
    Files,
    #[error("database evidence changed during processing artifact inspection")]
    Stale,
}

pub struct ProcessingInventoryService<Q> {
    recording: CaptureSourceInventoryService<Q>,
    queries: Arc<Q>,
    inspection: Arc<dyn ProcessingArtifactInspection>,
}

impl<Q: ProcessingInventoryQueries + ContentInventoryQueries + 'static>
    ProcessingInventoryService<Q>
{
    pub fn new(
        queries: Arc<Q>,
        capture: Arc<dyn CaptureSourceInspection>,
        inspection: Arc<dyn ProcessingArtifactInspection>,
    ) -> Self {
        Self {
            recording: CaptureSourceInventoryService::new(queries.clone(), capture),
            queries,
            inspection,
        }
    }

    pub async fn inspect(
        &self,
        recording_id: &str,
        scope: ContentInventoryScope,
    ) -> Result<RecordingProcessingInventory, InspectProcessingArtifactsError> {
        use InspectProcessingArtifactsError::*;
        let recording = self.recording.inspect(recording_id, scope).await?;
        let revision = recording.database.snapshot.observed_revision;
        let mut scan = self
            .inspection
            .start_processing_inventory()
            .await
            .map_err(|_| Files)?;
        self.observe_runs(scan.as_mut(), recording_id, revision, false)
            .await?;
        let mut conflicts = 0u64;
        let mut partial = false;
        if recording.database.snapshot.runs.runs > 0 {
            let mut after = None;
            loop {
                let ReadContentAudioReferences::Observed(batch) = self
                    .queries
                    .content_audio_references(after.as_deref(), revision)
                    .await?
                else {
                    return Err(Stale);
                };
                let found = scan
                    .processing_source_references(batch.references)
                    .await
                    .map_err(|_| Files)?;
                partial |= found.partial;
                if !found.run_ids.is_empty() {
                    let count = self
                        .queries
                        .count_processing_source_references(recording_id, &found.run_ids, revision)
                        .await?
                        .ok_or(Stale)?;
                    conflicts = conflicts.saturating_add(count);
                }
                let Some(next) = batch.next else { break };
                after = Some(next);
            }
        }
        self.observe_runs(scan.as_mut(), recording_id, revision, true)
            .await?;
        let mut processing = scan.finish().await.map_err(|_| Files)?;
        let saved_runs = &recording.database.snapshot.runs;
        let configured = processing.runs
            - processing
                .configurations
                .get(&ProcessingConfigurationEvidence::Absent)
                .copied()
                .unwrap_or_default();
        if self.queries.current_content_audio_revision().await? != revision
            || processing.runs != saved_runs.runs
            || processing.database_results != saved_runs.result_envelopes
            || processing.database_raw_results != saved_runs.raw_result_envelopes
            || configured != saved_runs.configuration_envelopes
        {
            return Err(Stale);
        }
        processing.source_locator_conflicts = conflicts;
        processing.uninspected_source_references = partial;
        Ok(RecordingProcessingInventory {
            recording,
            processing,
        })
    }

    async fn observe_runs(
        &self,
        scan: &mut dyn ProcessingArtifactScan,
        recording_id: &str,
        revision: ContentFactsRevision,
        recheck: bool,
    ) -> Result<(), InspectProcessingArtifactsError> {
        use InspectProcessingArtifactsError::*;
        let mut after = None;
        loop {
            let batch = self
                .queries
                .processing_inventory_runs(recording_id, after.as_deref(), revision)
                .await?
                .ok_or(Stale)?;
            let next = (batch.len() == PROCESSING_INVENTORY_BATCH)
                .then(|| batch.last().expect("full batch").id.clone());
            if !batch.is_empty() {
                scan.observe_runs(batch, recheck).await.map_err(|_| Files)?;
            }
            let Some(next) = next else { break };
            after = Some(next);
        }
        Ok(())
    }
}
