//! Bounded audio evidence for one retention page.
use super::evidence::{ContentFactsPage, ContentFactsRevision, MAX_CONTENT_FACTS_PAGE};
use crate::{CapabilityError, PersistenceError};
use async_trait::async_trait;
use parakeet_domain::ValidationError;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, sync::Arc};

pub const MAX_AUDIO_TRACKS_PER_RECORDING: usize = 16;
pub const AUDIO_REFERENCE_BATCH_SIZE: usize = 256;
pub const MAX_AUDIO_REFERENCE_SAMPLES: usize = 8;
pub const MAX_AUDIO_LOCATOR_BYTES: usize = 4096;
pub const MAX_AUDIO_HASH_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct ContentAudioLocator {
    pub reference: ContentAudioReference,
    pub source_key: String,
    pub source_kind: String,
    pub track_kind: Option<String>,
    pub ownership: Option<String>,
    pub saved_size_bytes: Option<u64>,
    pub saved_modified_unix_ms: Option<u64>,
    pub saved_sha256: Option<String>,
    pub available: bool,
    pub intentional_removal_plan_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentAudioReference {
    pub recording_id: String,
    pub track_id: String,
    pub path: Option<String>,
}

pub struct ContentAudioInventory {
    pub targets: Vec<ContentAudioLocator>,
    pub truncated_recordings: Vec<String>,
}

pub enum ReadContentAudioInventory {
    Observed(ContentAudioInventory),
    Stale(ContentFactsRevision),
}

pub struct ContentAudioReferenceBatch {
    pub references: Vec<ContentAudioReference>,
    pub next: Option<String>,
}

pub enum ReadContentAudioReferences {
    Observed(ContentAudioReferenceBatch),
    Stale(ContentFactsRevision),
}

#[async_trait]
pub trait ContentAudioQueries: Send + Sync {
    async fn content_audio_inventory(
        &self,
        recording_ids: &[String],
        expected: ContentFactsRevision,
    ) -> Result<ReadContentAudioInventory, PersistenceError>;

    async fn content_audio_references(
        &self,
        after: Option<&str>,
        expected: ContentFactsRevision,
    ) -> Result<ReadContentAudioReferences, PersistenceError>;

    async fn current_content_audio_revision(
        &self,
    ) -> Result<ContentFactsRevision, PersistenceError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AudioPhysicalKey {
    pub device: u64,
    pub inode: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioLocatorKind {
    Direct,
    PathAlias,
    SymbolicAlias,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioInspectionIssue {
    IntentionallyRemoved,
    InvalidLocator,
    UnreadableLocator,
    UnresolvedSymlink,
    SpecialFile,
    AliasLocator,
    UnrecognizedOwnership,
    HardLinked,
    MissingSavedFingerprint,
    SavedUnavailable,
    EmptyFile,
    ChangedSinceSaved,
    ChangedDuringInspection,
    HashBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ownership", rename_all = "snake_case")]
pub enum AudioOwnership {
    VerifiedAppOwned,
    ExternalOriginal,
    Uncertain { reason: AudioInspectionIssue },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AudioTrackObservation {
    IntentionallyRemoved,
    Missing,
    Uncertain {
        reason: AudioInspectionIssue,
    },
    Present {
        file: AudioPhysicalKey,
        locator: AudioLocatorKind,
        ownership: AudioOwnership,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedAudioTrack {
    pub reference: ContentAudioReference,
    pub observation: AudioTrackObservation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedAudioReference {
    pub reference: ContentAudioReference,
    pub locator: AudioLocatorKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedAudioFile {
    pub identity: AudioPhysicalKey,
    pub canonical_path: String,
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
    pub hard_links: u64,
    pub modified_ns: i128,
    pub changed_ns: i128,
    pub sha256: Option<String>,
    pub stable: bool,
    pub reference_count: usize,
    /// Bounded samples in saved track-ID order. Use the count for proof.
    pub references: Vec<ObservedAudioReference>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioInspection {
    pub tracks: Vec<ObservedAudioTrack>,
    /// One row per observed device and inode among the requested tracks.
    pub files: Vec<ObservedAudioFile>,
    pub examined_references: usize,
    pub reference_batches: usize,
    pub unresolved_references: usize,
    pub changed_references: usize,
    pub target_identity_changed: bool,
}

impl AudioInspection {
    fn empty() -> Self {
        Self {
            tracks: Vec::new(),
            files: Vec::new(),
            examined_references: 0,
            reference_batches: 0,
            unresolved_references: 0,
            changed_references: 0,
            target_identity_changed: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentAudioInspectionMode {
    Preview,
    ManualRecordingReview,
}

#[async_trait]
pub trait ContentAudioInspection: Send + Sync {
    async fn start_content_audio(
        &self,
        targets: Vec<ContentAudioLocator>,
        mode: ContentAudioInspectionMode,
    ) -> Result<Box<dyn ContentAudioScan>, CapabilityError>;
}

/// A single observation holds only page targets and bounded reference samples.
/// Dropping it before the final batch produces no observation.
#[async_trait]
pub trait ContentAudioScan: Send {
    fn has_reference_targets(&self) -> bool;
    async fn observe_references(
        self: Box<Self>,
        references: Vec<ContentAudioReference>,
    ) -> Result<Box<dyn ContentAudioScan>, CapabilityError>;
    async fn finish(self: Box<Self>) -> Result<AudioInspection, CapabilityError>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentAudioPage {
    pub revision: ContentFactsRevision,
    pub evaluated_at_ms: i64,
    pub recording_ids: Vec<String>,
    pub truncated_recordings: Vec<String>,
    pub inspection: AudioInspection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioReferenceProof {
    Exclusive,
    Shared,
    Incomplete,
}

impl ContentAudioPage {
    /// This covers saved audio locators only. Other dependencies and execution
    /// require separate evidence.
    pub fn references_complete(&self) -> bool {
        self.truncated_recordings.is_empty()
            && self.inspection.unresolved_references == 0
            && self.inspection.changed_references == 0
            && !self.inspection.target_identity_changed
    }

    pub fn reference_proof(&self, key: AudioPhysicalKey) -> Option<AudioReferenceProof> {
        self.inspection
            .files
            .iter()
            .find(|file| file.identity == key)
            .map(|file| {
                if file.reference_count > 1 {
                    AudioReferenceProof::Shared
                } else if self.references_complete()
                    && file.stable
                    && file.hard_links == 1
                    && file.reference_count == 1
                {
                    AudioReferenceProof::Exclusive
                } else {
                    AudioReferenceProof::Incomplete
                }
            })
    }

    /// Combines the locator's ownership and complete reference evidence.
    /// This remains a read-only observation, before policy and dependencies.
    pub fn exclusive_owned_file(&self, track_id: &str) -> Option<&ObservedAudioFile> {
        let track = self
            .inspection
            .tracks
            .iter()
            .find(|track| track.reference.track_id == track_id)?;
        let AudioTrackObservation::Present {
            file,
            locator: AudioLocatorKind::Direct,
            ownership: AudioOwnership::VerifiedAppOwned,
        } = track.observation
        else {
            return None;
        };
        (self.reference_proof(file) == Some(AudioReferenceProof::Exclusive))
            .then(|| {
                self.inspection.files.iter().find(|entry| {
                    entry.identity == file
                        && entry
                            .references
                            .first()
                            .is_some_and(|sample| sample.reference.track_id == track_id)
                })
            })
            .flatten()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReadContentAudioError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Inspection(#[from] CapabilityError),
    #[error("content retention policy or database evidence changed; refresh the preview")]
    Stale {
        expected: ContentFactsRevision,
        actual: ContentFactsRevision,
    },
}

pub struct ContentAudioService {
    queries: Arc<dyn ContentAudioQueries>,
    inspection: Arc<dyn ContentAudioInspection>,
}

impl ContentAudioService {
    pub fn new(
        queries: Arc<dyn ContentAudioQueries>,
        inspection: Arc<dyn ContentAudioInspection>,
    ) -> Self {
        Self {
            queries,
            inspection,
        }
    }

    pub async fn page(
        &self,
        facts: &ContentFactsPage,
    ) -> Result<ContentAudioPage, ReadContentAudioError> {
        let ids = facts
            .recordings
            .iter()
            .map(|row| row.recording_id.clone())
            .collect::<Vec<_>>();
        self.recordings(ids, facts.revision, facts.evaluated_at_ms)
            .await
    }

    pub(super) async fn current_revision(&self) -> Result<ContentFactsRevision, PersistenceError> {
        self.queries.current_content_audio_revision().await
    }

    pub(super) async fn recordings(
        &self,
        ids: Vec<String>,
        expected: ContentFactsRevision,
        evaluated_at_ms: i64,
    ) -> Result<ContentAudioPage, ReadContentAudioError> {
        if ids.len() > MAX_CONTENT_FACTS_PAGE as usize
            || ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
        {
            return Err(ValidationError(
                "audio inspection requires one bounded recording facts page".into(),
            )
            .into());
        }
        let inventory = self.inventory(&ids, expected).await?;
        self.inspect_inventory(
            ids,
            expected,
            evaluated_at_ms,
            inventory,
            ContentAudioInspectionMode::Preview,
        )
        .await
    }

    pub(super) async fn inventory(
        &self,
        ids: &[String],
        expected: ContentFactsRevision,
    ) -> Result<ContentAudioInventory, ReadContentAudioError> {
        match self.queries.content_audio_inventory(ids, expected).await? {
            ReadContentAudioInventory::Observed(inventory) => Ok(inventory),
            ReadContentAudioInventory::Stale(actual) => {
                Err(ReadContentAudioError::Stale { expected, actual })
            }
        }
    }

    pub(super) async fn inspect_inventory(
        &self,
        ids: Vec<String>,
        expected: ContentFactsRevision,
        evaluated_at_ms: i64,
        inventory: ContentAudioInventory,
        mode: ContentAudioInspectionMode,
    ) -> Result<ContentAudioPage, ReadContentAudioError> {
        let inspected = self.inspect(inventory.targets, expected, mode).await;
        let actual = self.queries.current_content_audio_revision().await?;
        if actual != expected {
            return Err(ReadContentAudioError::Stale { expected, actual });
        }
        Ok(ContentAudioPage {
            revision: expected,
            evaluated_at_ms,
            recording_ids: ids,
            truncated_recordings: inventory.truncated_recordings,
            inspection: inspected?,
        })
    }

    async fn inspect(
        &self,
        targets: Vec<ContentAudioLocator>,
        expected: ContentFactsRevision,
        mode: ContentAudioInspectionMode,
    ) -> Result<AudioInspection, ReadContentAudioError> {
        if targets.is_empty() {
            return Ok(AudioInspection::empty());
        }
        let mut scan = self.inspection.start_content_audio(targets, mode).await?;
        if scan.has_reference_targets() {
            let mut after = None;
            loop {
                let batch = match self
                    .queries
                    .content_audio_references(after.as_deref(), expected)
                    .await?
                {
                    ReadContentAudioReferences::Observed(batch) => batch,
                    ReadContentAudioReferences::Stale(actual) => {
                        return Err(ReadContentAudioError::Stale { expected, actual });
                    }
                };
                scan = scan.observe_references(batch.references).await?;
                let Some(next) = batch.next else {
                    break;
                };
                after = Some(next);
            }
        }
        Ok(scan.finish().await?)
    }
}
