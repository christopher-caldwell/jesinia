//! The SQLite portion of an explicit content review. This evidence is read-only.
use super::{inventory::*, validate_recording_id};
use crate::PersistenceError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

/// The stamp is bound to this recording, scope and evidence encoding. A later
/// review also needs to bind the selected physical library and file evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentReviewStamp {
    recording_id: String,
    scope: ContentInventoryScope,
    version: u16,
    digest: [u8; 32],
}

impl ContentReviewStamp {
    #[doc(hidden)]
    pub fn new(recording_id: String, scope: ContentInventoryScope, digest: [u8; 32]) -> Self {
        Self {
            recording_id,
            scope,
            version: 1,
            digest,
        }
    }

    pub fn recording_id(&self) -> &str {
        &self.recording_id
    }

    pub fn scope(&self) -> ContentInventoryScope {
        self.scope
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentBindingIssue {
    RecordingSource,
    WorkflowCheckpoint,
    Track,
    ProcessingRun,
    TranscriptSegment,
    Correction,
    TranscriptMembership,
    CandidateSource,
    CandidateDecision,
    SpeakerSuggestion,
    SuggestionResolution,
    NotesRevision,
    CleanupVersion,
    DictationReceipt,
    VoiceExample,
    AudioPlan,
    AudioJournal,
    MixedScratchReview,
    UnresolvedScratchReview,
    LiveScratchRecovery,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct ContentReviewBindings {
    pub issues: BTreeMap<ContentBindingIssue, u64>,
    /// Counts are of attributed reviews. Mixed reviews still require preservation
    /// of their unrelated and unresolved entries and independent authority.
    pub scratch_reviews: u64,
    pub restored_scratch_reviews: u64,
    pub linked_voice_examples: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentTreatment {
    Absent,
    Preserve,
    ReviewForRemoval,
    SplitMixedEnvelope,
    ClassifySourceTitle,
    ReplaceWithNeutralTitle,
    ProtectLiveRecovery,
    ReviewTerminalRetirement,
    PreserveHistoricalEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContentReviewTreatment {
    pub recording_row: ContentTreatment,
    pub user_title: ContentTreatment,
    pub generated_title: ContentTreatment,
    pub source_title: ContentTreatment,
    pub source_locators: ContentTreatment,
    pub source_envelopes: ContentTreatment,
    pub transcript_and_derived_copies: ContentTreatment,
    pub live_audio_journals: ContentTreatment,
    pub terminal_audio_journals: ContentTreatment,
    pub linked_enrollment: ContentTreatment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExactContentReview {
    pub inventory: ContentRemovalInventory,
    pub stamp: ContentReviewStamp,
    pub bindings: ContentReviewBindings,
    pub treatment: ContentReviewTreatment,
}

impl ExactContentReview {
    #[doc(hidden)]
    pub fn from_snapshot(
        snapshot: ContentInventorySnapshot,
        scope: ContentInventoryScope,
        digest: [u8; 32],
        bindings: ContentReviewBindings,
    ) -> Self {
        use ContentTreatment::*;
        let whole = scope == ContentInventoryScope::WholeRecording;
        let recording = &snapshot.recording;
        let journal = &snapshot.audio_journals;
        let existing = |present, treatment| if present { treatment } else { Absent };
        let keep = if whole { ReviewForRemoval } else { Preserve };
        let treatment = ContentReviewTreatment {
            recording_row: keep,
            user_title: existing(recording.user_title, keep),
            generated_title: existing(recording.generated_title, ReviewForRemoval),
            source_title: existing(
                recording.source_title,
                if whole {
                    ReviewForRemoval
                } else {
                    ClassifySourceTitle
                },
            ),
            source_locators: existing(
                snapshot.tracks.tracks > 0,
                if !whole {
                    Preserve
                } else if snapshot.tracks.external_locators > 0
                    || snapshot.tracks.unknown_ownership_locators > 0
                {
                    SplitMixedEnvelope
                } else {
                    ReviewForRemoval
                },
            ),
            source_envelopes: existing(
                recording.original_snapshot || recording.recording_metadata,
                if whole {
                    ReviewForRemoval
                } else {
                    SplitMixedEnvelope
                },
            ),
            transcript_and_derived_copies: ReviewForRemoval,
            live_audio_journals: existing(journal.live_intent, ProtectLiveRecovery),
            terminal_audio_journals: existing(
                journal.released_intents > 0 || journal.restored_intents > 0,
                if whole {
                    ReviewTerminalRetirement
                } else {
                    PreserveHistoricalEvidence
                },
            ),
            linked_enrollment: existing(
                snapshot.linked_enrollment || snapshot.unresolved_enrollment,
                Preserve,
            ),
        };
        Self {
            stamp: ContentReviewStamp::new(snapshot.recording_id.clone(), scope, digest),
            inventory: super::inventory::project_inventory(snapshot, scope),
            bindings,
            treatment,
        }
    }
}

#[async_trait]
pub trait ExactContentReviewQueries: Send + Sync {
    async fn exact_content_review(
        &self,
        recording_id: &str,
        scope: ContentInventoryScope,
    ) -> Result<Option<ExactContentReview>, PersistenceError>;
}

/// Freshness only. The returned review still carries its preservation and
/// dependency facts. This operation acquires no pool connection of its own.
#[async_trait]
pub trait ExactContentReviewStore<U>: Send + Sync {
    async fn revalidate_content_review(
        &self,
        unit: &mut U,
        expected: &ContentReviewStamp,
    ) -> Result<ContentReviewFreshness, PersistenceError>;
}

#[derive(Debug)]
pub enum ContentReviewFreshness {
    Unchanged(Box<ExactContentReview>),
    Changed,
    Missing,
}

pub struct ExactContentReviewService {
    queries: Arc<dyn ExactContentReviewQueries>,
}

impl ExactContentReviewService {
    pub fn new(queries: Arc<dyn ExactContentReviewQueries>) -> Self {
        Self { queries }
    }

    pub async fn inspect(
        &self,
        recording_id: &str,
        scope: ContentInventoryScope,
    ) -> Result<ExactContentReview, InspectContentInventoryError> {
        validate_recording_id(recording_id)?;
        self.queries
            .exact_content_review(recording_id, scope)
            .await?
            .ok_or(InspectContentInventoryError::NotFound)
    }
}
