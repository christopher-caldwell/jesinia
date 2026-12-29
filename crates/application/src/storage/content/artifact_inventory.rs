//! Read-only evidence for recovery journals and transient library files.
use super::{
    audio::{ContentAudioLocator, ReadContentAudioInventory},
    capture_inventory::CaptureSourceInspection,
    evidence::ContentFactsRevision,
    inventory::{ContentInventoryQueries, ContentInventoryScope},
    processing_inventory::*,
    removal::{AudioRecoveryState, AudioRemovalJournal},
};
use crate::{CapabilityError, PersistenceError, cleanup::CleanupReview};
use async_trait::async_trait;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};

pub const ARTIFACT_LEDGER_BATCH: usize = 8;

#[derive(Clone)]
pub enum ArtifactLedgerCursor {
    Cleanup(Option<String>),
    Audio(i64),
}

pub struct ScopedCleanupLedger {
    pub review: CleanupReview,
    /// Ordinals from the immutable file list with durable run membership.
    pub matching_ordinals: Vec<usize>,
}

pub enum ArtifactLedger {
    Cleanup(Box<ScopedCleanupLedger>),
    Audio(Box<AudioRemovalJournal>),
    UnresolvedCleanup,
    UnresolvedAudio,
}

pub struct ArtifactLedgerPage {
    pub ledgers: Vec<ArtifactLedger>,
    pub next: Option<ArtifactLedgerCursor>,
}

#[async_trait]
pub trait ArtifactLedgerQueries: ProcessingInventoryQueries {
    /// None denotes stale database evidence.
    async fn artifact_ledger_page(
        &self,
        recording: &str,
        cursor: ArtifactLedgerCursor,
        expected: ContentFactsRevision,
    ) -> Result<Option<ArtifactLedgerPage>, PersistenceError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactNamespace {
    Playback,
    Delivery,
    ClipboardRecovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactNameState {
    Absent,
    Verified,
    PresentUnverified,
    ActiveUnverified,
    ReadLimit,
    SymbolicLink,
    Shared,
    Changed,
    Conflict,
    Unsafe,
    Uncertain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerPhase {
    Reviewed,
    Live,
    NeedsAttention,
    Restoring,
    Staged,
    Settled,
    Restored,
    Released,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactLedgerKind {
    ScratchCleanup,
    OwnedAudio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerNamePair {
    OriginalOnly,
    StagedOnly,
    BothOccupied,
    BothAbsent,
    Unresolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactRecoveryEntryState {
    Pending,
    Moving,
    Staged,
    NeedsAttention,
    ReleaseIntent,
    VerifiedUnlinkReceipt,
    ObservedAbsenceReceipt,
}

impl From<AudioRecoveryState> for ArtifactRecoveryEntryState {
    fn from(value: AudioRecoveryState) -> Self {
        match value {
            AudioRecoveryState::Pending => Self::Pending,
            AudioRecoveryState::Moving => Self::Moving,
            AudioRecoveryState::Staged => Self::Staged,
            AudioRecoveryState::NeedsAttention => Self::NeedsAttention,
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub struct ArtifactLedgerCounts {
    pub phases: BTreeMap<LedgerPhase, u64>,
    pub entries: BTreeMap<ArtifactRecoveryEntryState, u64>,
    pub original_names: BTreeMap<ArtifactNameState, u64>,
    pub staging_names: BTreeMap<ArtifactNameState, u64>,
    pub paired_names: BTreeMap<LedgerNamePair, u64>,
    pub mixed_recording_ledgers: u64,
    pub unresolved_ledgers: u64,
    pub active_or_uncertain_ownership: u64,
    pub saved_source_conflicts: u64,
    /// Includes live ledgers and unexpected evidence under terminal names.
    pub unresolved_pairs: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct TransientArtifactCounts {
    /// Namespace-wide facts with no durable recording association.
    pub unattributed_names: BTreeMap<ArtifactNameState, u64>,
    /// A selected recording's source points to this namespace. Preserve it.
    pub saved_source_references: u64,
    pub coverage_partial: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct RecoveryArtifactEvidence {
    pub journals: BTreeMap<ArtifactLedgerKind, ArtifactLedgerCounts>,
    pub transient: BTreeMap<ArtifactNamespace, TransientArtifactCounts>,
    pub playback_activity: ArtifactActivity,
    pub source_locator_inventory_partial: bool,
    pub journal_snapshot_mismatch: bool,
    pub changed_during_inspection: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactActivity {
    #[default]
    Unknown,
    Idle,
    Active,
}

#[derive(Debug, Serialize)]
pub struct RecordingArtifactInventory {
    pub recording: RecordingProcessingInventory,
    pub artifacts: RecoveryArtifactEvidence,
}

#[async_trait]
pub trait RecoveryArtifactInspection: Send + Sync {
    async fn start_artifact_inventory(
        &self,
        locators: Vec<ContentAudioLocator>,
        locators_partial: bool,
    ) -> Result<Box<dyn RecoveryArtifactScan>, CapabilityError>;
}

#[async_trait]
pub trait RecoveryArtifactScan: Send {
    /// Returns a private digest of the scoped ledger and anchored name observations.
    async fn observe_ledgers(
        &mut self,
        ledgers: Vec<ArtifactLedger>,
        recheck: bool,
    ) -> Result<[u8; 32], CapabilityError>;

    async fn finish(self: Box<Self>) -> Result<RecoveryArtifactEvidence, CapabilityError>;
}

#[derive(Debug, thiserror::Error)]
pub enum InspectRecoveryArtifactsError {
    #[error(transparent)]
    Processing(#[from] InspectProcessingArtifactsError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error("recovery artifact evidence could not be inspected")]
    Files,
    #[error("database evidence changed during recovery artifact inspection")]
    Stale,
}

pub struct RecordingArtifactInventoryService<Q> {
    recording: ProcessingInventoryService<Q>,
    queries: Arc<Q>,
    inspection: Arc<dyn RecoveryArtifactInspection>,
}

impl<Q: ArtifactLedgerQueries + ContentInventoryQueries + 'static>
    RecordingArtifactInventoryService<Q>
{
    pub fn new(
        queries: Arc<Q>,
        capture: Arc<dyn CaptureSourceInspection>,
        processing: Arc<dyn ProcessingArtifactInspection>,
        inspection: Arc<dyn RecoveryArtifactInspection>,
    ) -> Self {
        Self {
            recording: ProcessingInventoryService::new(queries.clone(), capture, processing),
            queries,
            inspection,
        }
    }

    pub async fn inspect(
        &self,
        recording_id: &str,
        scope: ContentInventoryScope,
    ) -> Result<RecordingArtifactInventory, InspectRecoveryArtifactsError> {
        use InspectRecoveryArtifactsError::*;
        let recording = self.recording.inspect(recording_id, scope).await?;
        let revision = recording.recording.database.snapshot.observed_revision;
        let endpoints = self
            .queries
            .content_audio_inventory(&[recording_id.to_owned()], revision)
            .await?;
        let ReadContentAudioInventory::Observed(endpoints) = endpoints else {
            return Err(Stale);
        };
        let mut scan = self
            .inspection
            .start_artifact_inventory(
                endpoints.targets,
                !endpoints.truncated_recordings.is_empty(),
            )
            .await
            .map_err(|_| Files)?;

        let observed = self
            .observe(scan.as_mut(), recording_id, revision, false)
            .await?;
        let rechecked = self
            .observe(scan.as_mut(), recording_id, revision, true)
            .await?;
        let mut artifacts = scan.finish().await.map_err(|_| Files)?;
        if self.queries.current_content_audio_revision().await? != revision {
            return Err(Stale);
        }
        artifacts.changed_during_inspection |= observed != rechecked;
        let snapshot = &recording.recording.database.snapshot.audio_journals;
        let owned = artifacts.journals.get(&ArtifactLedgerKind::OwnedAudio);
        let phase = |state| {
            owned
                .and_then(|counts| counts.phases.get(&state))
                .copied()
                .unwrap_or_default()
        };
        let entries = |state| {
            owned
                .and_then(|counts| counts.entries.get(&state))
                .copied()
                .unwrap_or_default()
        };
        artifacts.journal_snapshot_mismatch = owned
            .map_or(0, |counts| counts.phases.values().sum::<u64>())
            != snapshot.intents
            || phase(LedgerPhase::Restored) != snapshot.restored_intents
            || phase(LedgerPhase::Released) != snapshot.released_intents
            || (phase(LedgerPhase::Settled) > 0) != snapshot.live_settled_intent
            || entries(ArtifactRecoveryEntryState::ReleaseIntent) != snapshot.pending_release_rows
            || entries(ArtifactRecoveryEntryState::VerifiedUnlinkReceipt)
                != snapshot.verified_unlinks
            || entries(ArtifactRecoveryEntryState::ObservedAbsenceReceipt)
                != snapshot.observed_absences;
        Ok(RecordingArtifactInventory {
            recording,
            artifacts,
        })
    }

    async fn observe(
        &self,
        scan: &mut dyn RecoveryArtifactScan,
        recording: &str,
        revision: ContentFactsRevision,
        recheck: bool,
    ) -> Result<[u8; 32], InspectRecoveryArtifactsError> {
        use InspectRecoveryArtifactsError::*;
        let mut digest = Sha256::new();
        for start in [
            ArtifactLedgerCursor::Cleanup(None),
            ArtifactLedgerCursor::Audio(0),
        ] {
            let mut cursor = start;
            loop {
                let page = self
                    .queries
                    .artifact_ledger_page(recording, cursor, revision)
                    .await?
                    .ok_or(Stale)?;
                if !page.ledgers.is_empty() {
                    digest.update(
                        scan.observe_ledgers(page.ledgers, recheck)
                            .await
                            .map_err(|_| Files)?,
                    );
                }
                let Some(next) = page.next else { break };
                cursor = next;
            }
        }
        Ok(digest.finalize().into())
    }
}
