//! Read-only database evidence for the content-retention policy.
use crate::PersistenceError;
use async_trait::async_trait;
use parakeet_domain::{ValidationError, storage::content::*};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

mod projection;
pub use projection::*;

pub const MAX_CONTENT_FACTS_PAGE: u32 = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentFactsRevision {
    pub policy: u64,
    pub evidence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ContentPolicySelection {
    Saved,
    Hypothetical { policy: ContentRetentionPolicy },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentFactsCursor {
    pub after_recording_id: String,
    pub revision: ContentFactsRevision,
    pub now_ms: i64,
    pub selection: ContentPolicySelection,
}

#[derive(Debug, Clone)]
pub struct ContentFactsPageInput {
    pub selection: ContentPolicySelection,
    pub now_ms: i64,
    pub limit: u32,
    pub after: Option<ContentFactsCursor>,
    /// Also permits rechecking the first page against an earlier observation.
    pub expected_revision: Option<ContentFactsRevision>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionRecordingCategory {
    NativeMeeting,
    ImportedMeeting,
    Dictation,
    File,
    YouTube,
    Unknown,
    Contradictory,
}

impl RetentionRecordingCategory {
    fn policy_category(self) -> Option<ContentCategory> {
        match self {
            Self::NativeMeeting | Self::ImportedMeeting => Some(ContentCategory::Meeting),
            Self::Dictation => Some(ContentCategory::Dictation),
            Self::File | Self::YouTube => Some(ContentCategory::Other),
            Self::Unknown | Self::Contradictory => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RetentionRecordingTime {
    Known { unix_ms: i64 },
    Missing,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ContentWorkEvidence {
    VerifiedTranscription {
        candidate_id: String,
        run_ids: Vec<String>,
    },
    ConfirmedDelivery {
        receipt_id: String,
    },
    UnknownCategory,
    ContradictoryCategory,
    ActiveWork,
    PendingPreview,
    RecoverableWork,
    FailedWork,
    IncompleteCapture,
    UnknownWorkflow,
    EvidenceLimit,
    MissingCurrent,
    TranscriptIntentionallyDeleted,
    AmbiguousCurrent,
    UnverifiedLegacyCurrent,
    IncompleteCurrentCoverage,
    ContradictoryCurrent,
    MissingDelivery,
    AmbiguousDelivery,
    FailedDelivery,
    UnverifiedDelivery,
}

impl ContentWorkEvidence {
    fn policy_work(&self) -> ContentWork {
        match self {
            Self::VerifiedTranscription { .. } => ContentWork::Complete {
                outcome: Some(SuccessfulContentOutcome::VerifiedTranscription),
            },
            Self::ConfirmedDelivery { .. } => ContentWork::Complete {
                outcome: Some(SuccessfulContentOutcome::ConfirmedDictationDelivery),
            },
            Self::ActiveWork
            | Self::PendingPreview
            | Self::RecoverableWork
            | Self::IncompleteCapture
            | Self::IncompleteCurrentCoverage
            | Self::TranscriptIntentionallyDeleted
            | Self::MissingCurrent
            | Self::MissingDelivery => ContentWork::Incomplete,
            Self::FailedWork | Self::FailedDelivery => ContentWork::Failed,
            Self::UnverifiedDelivery | Self::UnverifiedLegacyCurrent => {
                ContentWork::Complete { outcome: None }
            }
            _ => ContentWork::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluatedContentRecording {
    pub recording_id: String,
    pub category: RetentionRecordingCategory,
    pub recorded_at: RetentionRecordingTime,
    pub protected: bool,
    pub current_revision: Option<i64>,
    pub pending_preview_id: Option<String>,
    pub work: ContentWorkEvidence,
    /// Policy eligibility only. Paths, dependencies, and removal readiness are
    /// outside this database evidence page.
    pub audio: Option<ContentRetentionDecision>,
    pub transcript: Option<ContentRetentionDecision>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentFactsPage {
    pub revision: ContentFactsRevision,
    pub evaluated_at_ms: i64,
    pub selection: ContentPolicySelection,
    pub effective_policy: ContentRetentionPolicy,
    pub recordings: Vec<EvaluatedContentRecording>,
    pub next: Option<ContentFactsCursor>,
}

pub struct ContentFactsSnapshot {
    pub revision: ContentFactsRevision,
    pub saved_policy: ContentRetentionPolicy,
    pub recordings: Vec<RecordingEvidence>,
    pub has_more: bool,
}

pub enum ReadContentFactsSnapshot {
    Observed(ContentFactsSnapshot),
    Stale {
        expected: ContentFactsRevision,
        actual: ContentFactsRevision,
    },
}

#[async_trait]
pub trait RecordingContentFactsQueries: Send + Sync {
    async fn recording_content_facts(
        &self,
        recording_id: &str,
        expected_revision: Option<ContentFactsRevision>,
    ) -> Result<ReadContentFactsSnapshot, PersistenceError>;
}

#[async_trait]
pub trait ContentFactsQueries: Send + Sync {
    async fn content_facts_snapshot(
        &self,
        after_recording_id: Option<&str>,
        limit: u32,
        expected_revision: Option<ContentFactsRevision>,
    ) -> Result<ReadContentFactsSnapshot, PersistenceError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ReadContentFactsError {
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error("content retention policy or database evidence changed; restart the preview")]
    Stale {
        expected: ContentFactsRevision,
        actual: ContentFactsRevision,
    },
}

pub struct ContentFactsService {
    queries: Arc<dyn ContentFactsQueries>,
}

impl ContentFactsService {
    pub fn new(queries: Arc<dyn ContentFactsQueries>) -> Self {
        Self { queries }
    }

    pub async fn page(
        &self,
        input: ContentFactsPageInput,
    ) -> Result<ContentFactsPage, ReadContentFactsError> {
        if !(1..=MAX_CONTENT_FACTS_PAGE).contains(&input.limit) || input.now_ms < 0 {
            return Err(ValidationError(
                "content preview requires a page of 1–40 rows and a valid Unix clock".into(),
            )
            .into());
        }
        let mut expected = input.expected_revision;
        let after = if let Some(cursor) = &input.after {
            if cursor.now_ms != input.now_ms
                || cursor.selection != input.selection
                || expected.is_some_and(|revision| revision != cursor.revision)
            {
                return Err(ValidationError(
                    "content preview cursor does not match the policy, clock or expected revision"
                        .into(),
                )
                .into());
            }
            expected = Some(cursor.revision);
            Some(cursor.after_recording_id.as_str())
        } else {
            None
        };
        let snapshot = match self
            .queries
            .content_facts_snapshot(after, input.limit, expected)
            .await?
        {
            ReadContentFactsSnapshot::Observed(snapshot) => snapshot,
            ReadContentFactsSnapshot::Stale { expected, actual } => {
                return Err(ReadContentFactsError::Stale { expected, actual });
            }
        };
        let effective_policy = match &input.selection {
            ContentPolicySelection::Saved => snapshot.saved_policy,
            ContentPolicySelection::Hypothetical { policy } => policy.clone(),
        };
        let recordings = snapshot
            .recordings
            .into_iter()
            .map(|recording| recording.evaluate(&effective_policy, input.now_ms))
            .collect::<Vec<_>>();
        let next = recordings
            .last()
            .filter(|_| snapshot.has_more)
            .map(|last| ContentFactsCursor {
                after_recording_id: last.recording_id.clone(),
                revision: snapshot.revision,
                now_ms: input.now_ms,
                selection: input.selection.clone(),
            });
        Ok(ContentFactsPage {
            revision: snapshot.revision,
            evaluated_at_ms: input.now_ms,
            selection: input.selection,
            effective_policy,
            recordings,
            next,
        })
    }
}
