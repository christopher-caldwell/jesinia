//! Recording-scoped SQLite inventory for future content removal planning.
use super::{evidence::ContentFactsRevision, validate_recording_id};
use crate::PersistenceError;
use async_trait::async_trait;
use jesinia_domain::ValidationError;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// This sentinel is a lower bound. Filtered counts from a capped parent group
/// also have incomplete coverage, even when their observed value is zero.
pub const CONTENT_INVENTORY_LOOKAHEAD: u64 = 129;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentInventoryDepth {
    Quick,
    Complete,
}

impl ContentInventoryDepth {
    pub fn count_lookahead(self) -> Option<u64> {
        match self {
            Self::Quick => Some(CONTENT_INVENTORY_LOOKAHEAD),
            Self::Complete => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentInventoryScope {
    TranscriptOnly,
    WholeRecording,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InventorySource {
    NativeCapture,
    LegacyCatalog,
    ArtifactFolder,
    ExternalFile,
    DownloadedMedia,
    Dictation,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InventoryCaptureExclusion {
    Dismissed,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingCopies {
    pub source: InventorySource,
    pub original_snapshot: bool,
    pub recognized_transcript_envelope: bool,
    pub recording_metadata: bool,
    pub source_title: bool,
    pub user_title: bool,
    pub generated_title: bool,
    pub finalization_checkpoint: bool,
    pub analysis_checkpoint: bool,
    pub analysis_history: bool,
    pub unfinished_workflow: bool,
    pub partial_capture_recorded: bool,
    pub capture_exclusion: Option<InventoryCaptureExclusion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptCopies {
    pub segments: u64,
    pub imported_segments: u64,
    pub segments_outside_current: u64,
    pub speaker_claim_segments: u64,
    pub original_members: u64,
    pub current_members: u64,
    pub original_projected_segments: u64,
    pub current_projected_segments: u64,
    pub corrections: u64,
    pub undo_rows: u64,
    pub manual_unknown_rows: u64,
    pub profile_linked_corrections: u64,
    pub candidate_reserved: bool,
    pub candidate_sources: u64,
    pub candidate_attempt_slots: u64,
    pub candidate_decisions: u64,
    pub accepted_decisions: u64,
    pub ambiguous_membership: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunCopies {
    pub runs: u64,
    pub configuration_envelopes: u64,
    pub result_envelopes: u64,
    pub raw_result_envelopes: u64,
    pub transcript_attempts: u64,
    pub diarization_attempts: u64,
    pub failed_or_interrupted: u64,
    pub activity_recorded: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedCopies {
    pub speaker_suggestions: u64,
    pub suggestion_resolutions: u64,
    pub profile_linked_resolutions: u64,
    pub note_revisions: u64,
    pub notes_template_reference: bool,
    pub assistance_claims: u64,
    pub unfinished_assistance: bool,
    pub dictation_receipts: u64,
    pub dictation_raw_copies: u64,
    pub dictation_enhanced_copies: u64,
    /// Saved AI cleanup versions carrying transcript text.
    #[serde(default)]
    pub cleanup_versions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackCopies {
    pub tracks: u64,
    pub saved_locators: u64,
    pub available_locators: u64,
    pub external_locators: u64,
    pub unknown_ownership_locators: u64,
    pub removed_locators: u64,
    pub playback_tracks: u64,
    pub locator_history_tracks: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioJournalCopies {
    pub reviewed_plans: u64,
    pub intents: u64,
    pub live_intent: bool,
    pub live_settled_intent: bool,
    pub restored_intents: u64,
    pub released_intents: u64,
    pub recovery_entries: u64,
    pub release_rows: u64,
    pub pending_release_rows: u64,
    pub verified_unlinks: u64,
    pub observed_absences: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentInventorySnapshot {
    pub recording_id: String,
    /// Diagnostic revision from this read snapshot. It does not cover every
    /// inventoried input and cannot serve as a removal approval.
    pub observed_revision: ContentFactsRevision,
    /// A quick read can have lower bounds at this cap. A complete read
    /// has no cap; its counts are exact for the observed SQLite snapshot.
    pub count_lookahead: Option<u64>,
    pub protected: bool,
    pub linked_enrollment: bool,
    pub unresolved_enrollment: bool,
    pub recording: RecordingCopies,
    pub transcript: TranscriptCopies,
    pub runs: RunCopies,
    pub derived: DerivedCopies,
    pub tracks: TrackCopies,
    pub audio_journals: AudioJournalCopies,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InventoryDependency {
    RecordingProtection,
    LinkedEnrollment,
    UnresolvedEnrollment,
    RunningProcessing,
    UnfinishedWorkflow,
    UnfinishedAssistance,
    PendingTranscriptDecision,
    AmbiguousMembership,
    BoundedDatabaseCoverage,
    LiveAudioJournal,
    TerminalJournalRetirement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UninspectedContentEvidence {
    SourceAndImportCopies,
    CaptureRecoveryAndSidecars,
    RunScratchAndResumableChunks,
    PlaybackAndDeliveryScratch,
    CleanupReviewAndRecoveryPayloads,
    ExternalLocatorsAndFileAliases,
    LiveOwnership,
    ExplicitExportsAndBackupCopies,
    DatabaseSidecars,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SharedContentToPreserve {
    OtherRecordings,
    SpeakerProfilesAndUnrelatedExamples,
    NotesTemplatesAndAssistancePreferences,
    PromptProfilesAndShortcutSettings,
    LibraryStoragePolicyAndCursorKey,
    ExternalOriginals,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentRemovalInventory {
    pub scope: ContentInventoryScope,
    pub snapshot: ContentInventorySnapshot,
    pub dependencies: Vec<InventoryDependency>,
    pub unresolved: Vec<UninspectedContentEvidence>,
    pub preserve_shared: Vec<SharedContentToPreserve>,
}

#[async_trait]
pub trait ContentInventoryQueries: Send + Sync {
    /// Return one consistent scoped read without materializing content text.
    async fn recording_content_inventory(
        &self,
        recording_id: &str,
        depth: ContentInventoryDepth,
    ) -> Result<Option<ContentInventorySnapshot>, PersistenceError>;
}

#[derive(Debug, thiserror::Error)]
pub enum InspectContentInventoryError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error("recording not found")]
    NotFound,
}

pub struct ContentInventoryService {
    queries: Arc<dyn ContentInventoryQueries>,
}

impl ContentInventoryService {
    pub fn new(queries: Arc<dyn ContentInventoryQueries>) -> Self {
        Self { queries }
    }

    pub async fn inspect(
        &self,
        recording_id: &str,
        scope: ContentInventoryScope,
    ) -> Result<ContentRemovalInventory, InspectContentInventoryError> {
        self.inspect_at_depth(recording_id, scope, ContentInventoryDepth::Quick)
            .await
    }

    /// Explicit review of all scoped SQLite groups in one read snapshot.
    pub async fn inspect_complete(
        &self,
        recording_id: &str,
        scope: ContentInventoryScope,
    ) -> Result<ContentRemovalInventory, InspectContentInventoryError> {
        self.inspect_at_depth(recording_id, scope, ContentInventoryDepth::Complete)
            .await
    }

    async fn inspect_at_depth(
        &self,
        recording_id: &str,
        scope: ContentInventoryScope,
        depth: ContentInventoryDepth,
    ) -> Result<ContentRemovalInventory, InspectContentInventoryError> {
        validate_recording_id(recording_id)?;
        let snapshot = self
            .queries
            .recording_content_inventory(recording_id, depth)
            .await?
            .ok_or(InspectContentInventoryError::NotFound)?;
        Ok(project_inventory(snapshot, scope))
    }
}

pub(super) fn project_inventory(
    snapshot: ContentInventorySnapshot,
    scope: ContentInventoryScope,
) -> ContentRemovalInventory {
    let dependencies = dependencies(&snapshot, scope);
    use SharedContentToPreserve::*;
    use UninspectedContentEvidence::*;
    ContentRemovalInventory {
        scope,
        snapshot,
        dependencies,
        unresolved: vec![
            SourceAndImportCopies,
            CaptureRecoveryAndSidecars,
            RunScratchAndResumableChunks,
            PlaybackAndDeliveryScratch,
            CleanupReviewAndRecoveryPayloads,
            ExternalLocatorsAndFileAliases,
            LiveOwnership,
            ExplicitExportsAndBackupCopies,
            DatabaseSidecars,
        ],
        preserve_shared: vec![
            OtherRecordings,
            SpeakerProfilesAndUnrelatedExamples,
            NotesTemplatesAndAssistancePreferences,
            PromptProfilesAndShortcutSettings,
            LibraryStoragePolicyAndCursorKey,
            ExternalOriginals,
        ],
    }
}

fn dependencies(
    observed: &ContentInventorySnapshot,
    scope: ContentInventoryScope,
) -> Vec<InventoryDependency> {
    use InventoryDependency::*;
    let journals = &observed.audio_journals;
    let transcript = &observed.transcript;
    let derived = &observed.derived;
    // Every limited parent group is listed here, including the groups feeding
    // filtered counts and nested relationship scans.
    let capped = [
        transcript.segments,
        transcript.imported_segments,
        transcript.original_members,
        transcript.current_members,
        transcript.original_projected_segments,
        transcript.current_projected_segments,
        transcript.corrections,
        transcript.candidate_sources,
        transcript.candidate_decisions,
        observed.runs.runs,
        derived.speaker_suggestions,
        derived.suggestion_resolutions,
        derived.note_revisions,
        derived.assistance_claims,
        derived.cleanup_versions,
        derived.dictation_receipts,
        observed.tracks.tracks,
        journals.reviewed_plans,
        journals.intents,
        journals.recovery_entries,
        journals.release_rows,
    ]
    .into_iter()
    .any(|count| observed.count_lookahead.is_some_and(|cap| count >= cap));
    [
        (observed.protected, RecordingProtection),
        (observed.linked_enrollment, LinkedEnrollment),
        (observed.unresolved_enrollment, UnresolvedEnrollment),
        (observed.runs.activity_recorded, RunningProcessing),
        (observed.recording.unfinished_workflow, UnfinishedWorkflow),
        (derived.unfinished_assistance, UnfinishedAssistance),
        (transcript.candidate_reserved, PendingTranscriptDecision),
        (transcript.ambiguous_membership, AmbiguousMembership),
        (capped, BoundedDatabaseCoverage),
        (journals.live_intent, LiveAudioJournal),
        (
            scope == ContentInventoryScope::WholeRecording
                && (journals.restored_intents > 0 || journals.released_intents > 0),
            TerminalJournalRetirement,
        ),
    ]
    .into_iter()
    .filter_map(|(present, dependency)| present.then_some(dependency))
    .collect()
}
