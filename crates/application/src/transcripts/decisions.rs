use std::sync::Arc;

use async_trait::async_trait;
use parakeet_domain::TranscriptSegment;
use serde::{Deserialize, Serialize};

use crate::{PersistenceError, processing::RunProcessingInput};

use super::{
    CandidateState, ReadRetainedCorrectionError, RecordingOriginal, RetainedCorrectionHistory,
    RetainedCorrectionInput, TranscriptCandidate, TranscriptCandidateQueries, TranscriptSelection,
    TranscriptSelectionQueries,
};

#[derive(Debug)]
pub struct TranscriptInspection {
    pub selection: TranscriptSelection,
    pub current: TranscriptSelectionImpact,
    pub original: TranscriptSelectionImpact,
    pub preview: Option<TranscriptPreview>,
    pub restore: RestoreOriginalReadiness,
    /// Targets outside Current with saved history, including fully undone edits.
    /// Active impact is reported separately in `current`.
    pub retained_correction_targets: Vec<String>,
}

#[derive(Debug)]
pub struct TranscriptSelectionImpact {
    pub segment_count: usize,
    /// Number of distinct segment IDs in this selection with active text or speaker overrides.
    pub applicable_correction_targets: usize,
    /// Exact segment IDs with active overrides outside this selection.
    pub unresolved_correction_targets: Vec<String>,
    /// Active targets that apply to Current and would stop applying in this selection.
    pub newly_unresolved_correction_targets: Vec<String>,
}

impl TranscriptSelectionImpact {
    pub fn unresolved_correction_count(&self) -> usize {
        self.unresolved_correction_targets.len()
    }
}

#[derive(Debug)]
pub struct TranscriptPreview {
    pub candidate: TranscriptCandidate,
    pub blockers: Vec<PreviewBlocker>,
    /// One entry per attached source attempt, including empty and interrupted attempts.
    pub attempts: Vec<PreviewAttempt>,
    /// Impact on Current if this evidence were selected. Eligibility is reported separately.
    pub impact: TranscriptSelectionImpact,
}

#[derive(Debug)]
pub struct PreviewAttempt {
    pub run: PreviewRunReceipt,
    pub segments: Vec<TranscriptSegment>,
}

/// Attempt provenance for transcript inspection. The full processing report
/// remains available through the run inspector.
#[derive(Debug, Serialize)]
pub struct PreviewRunReceipt {
    pub id: String,
    pub model: String,
    pub model_revision: String,
    pub status: String,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub error: Option<String>,
    pub request: RunProcessingInput,
    pub retry_of_run_id: Option<String>,
    pub finalization_id: Option<String>,
    pub analysis_id: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct PreviewPage {
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "track_id", rename_all = "snake_case")]
pub enum PreviewBlocker {
    RevisionChanged,
    SourceInventoryChanged,
    PartialRecording,
    SourcePending(String),
    SourceIneligible(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreOriginalReadiness {
    PreviewPending,
    OriginalAbsent,
    AlreadySelected,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateDecision {
    Accept,
    Discard,
}

#[derive(Clone, Debug)]
pub struct DecideCandidateInput {
    pub recording_id: String,
    pub candidate_id: String,
    pub expected_revision: i64,
    pub decision: CandidateDecision,
}

/// Historical outcome. Current membership can change independently after this commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CandidateDecisionReceipt {
    pub recording_id: String,
    pub candidate_id: String,
    pub decision: CandidateDecision,
    pub expected_revision: i64,
    pub resulting_revision: i64,
    pub finalization_id: Option<String>,
    pub analysis_id: Option<String>,
    /// Exact attached attempt IDs at decision time, in source order.
    pub run_ids: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct TranscriptInitialization {
    pub revision: i64,
    pub run_ids: Vec<String>,
}

#[derive(Debug)]
pub struct CandidateRunProvenance {
    pub recording_id: String,
    pub candidate_id: String,
    pub initialization: Option<TranscriptInitialization>,
}

/// Disposition of a generated cohort. Current is read independently.
#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TranscriptDisposition {
    Initialized {
        candidate_id: String,
        #[serde(flatten)]
        initialization: TranscriptInitialization,
    },
    Preview {
        candidate_id: String,
        base_revision: i64,
        state: CandidateState,
    },
    Accepted {
        candidate_id: String,
        receipt: CandidateDecisionReceipt,
    },
    Discarded {
        candidate_id: String,
        receipt: CandidateDecisionReceipt,
    },
    Unresolved {
        candidate_id: String,
    },
}

#[derive(Clone, Debug)]
pub struct RestoreOriginalInput {
    pub recording_id: String,
    pub expected_revision: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct RestoreOriginalResult {
    pub revision: i64,
    pub changed: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum InspectTranscriptError {
    #[error("transcript recording not found")]
    NotFound,
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
}

#[derive(Debug, thiserror::Error)]
pub enum ReadOriginalTranscriptError {
    #[error("transcript recording not found")]
    NotFound,
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
}

#[derive(Debug, thiserror::Error)]
pub enum DecideCandidateError {
    #[error("transcript recording not found")]
    NotFound,
    #[error("selection revision is now {actual}")]
    RevisionConflict { actual: i64 },
    #[error("the named candidate does not own Preview")]
    CandidateChanged,
    #[error("candidate has a different committed decision or request revision")]
    AlreadyDecided,
    #[error("candidate cannot be accepted in state {0:?}")]
    Ineligible(CandidateState),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
}

#[derive(Debug, thiserror::Error)]
pub enum RestoreOriginalError {
    #[error("transcript recording not found")]
    NotFound,
    #[error("selection revision is now {actual}")]
    RevisionConflict { actual: i64 },
    #[error("resolve the pending Preview before restoring Original")]
    PreviewPending,
    #[error("no Original transcript evidence is selected")]
    OriginalAbsent,
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
}

#[async_trait]
pub trait TranscriptDecisionQueries:
    TranscriptSelectionQueries + TranscriptCandidateQueries
{
    /// Read selection, Preview and correction impact from one snapshot.
    async fn inspect_transcript(
        &self,
        recording_id: &str,
        preview_page: Option<PreviewPage>,
    ) -> Result<Option<TranscriptInspection>, PersistenceError>;

    /// Read an exact target and one history page within the requested snapshot.
    async fn retained_correction_history(
        &self,
        input: &RetainedCorrectionInput,
    ) -> Result<RetainedCorrectionHistory, ReadRetainedCorrectionError>;

    /// Read the candidate marker and initialization receipt without the run output.
    async fn candidate_run_provenance(
        &self,
        run_id: &str,
    ) -> Result<Option<CandidateRunProvenance>, PersistenceError>;

    /// Read historical outcome by exact identity, independently of current ownership.
    async fn candidate_decision(
        &self,
        recording_id: &str,
        candidate_id: &str,
    ) -> Result<Option<CandidateDecisionReceipt>, PersistenceError>;
}

#[async_trait]
pub trait TranscriptDecisionWrites: Send + Sync {
    /// Compare revision, owner and eligibility at commit. An exact repeat of a
    /// committed request returns the historical receipt without another write.
    async fn decide_candidate(
        &self,
        input: &DecideCandidateInput,
    ) -> Result<CandidateDecisionReceipt, DecideCandidateError>;

    async fn restore_original(
        &self,
        input: &RestoreOriginalInput,
    ) -> Result<RestoreOriginalResult, RestoreOriginalError>;
}

pub struct TranscriptDecisionService {
    queries: Arc<dyn TranscriptDecisionQueries>,
    writes: Arc<dyn TranscriptDecisionWrites>,
}

impl TranscriptDecisionService {
    pub fn new(
        queries: Arc<dyn TranscriptDecisionQueries>,
        writes: Arc<dyn TranscriptDecisionWrites>,
    ) -> Self {
        Self { queries, writes }
    }

    pub async fn inspect(
        &self,
        recording_id: &str,
    ) -> Result<TranscriptInspection, InspectTranscriptError> {
        self.inspect_with_page(recording_id, None).await
    }

    pub async fn inspect_page(
        &self,
        recording_id: &str,
        page: PreviewPage,
    ) -> Result<TranscriptInspection, InspectTranscriptError> {
        self.inspect_with_page(recording_id, Some(page)).await
    }

    async fn inspect_with_page(
        &self,
        recording_id: &str,
        preview_page: Option<PreviewPage>,
    ) -> Result<TranscriptInspection, InspectTranscriptError> {
        self.queries
            .inspect_transcript(recording_id, preview_page)
            .await?
            .ok_or(InspectTranscriptError::NotFound)
    }

    pub async fn retained_correction_history(
        &self,
        input: RetainedCorrectionInput,
    ) -> Result<RetainedCorrectionHistory, ReadRetainedCorrectionError> {
        self.queries.retained_correction_history(&input).await
    }

    pub async fn generated_disposition<'a>(
        &self,
        run_ids: impl IntoIterator<Item = &'a str>,
    ) -> Result<Option<TranscriptDisposition>, PersistenceError> {
        let mut cohort: Option<CandidateRunProvenance> = None;
        for id in run_ids {
            let Some(provenance) = self.queries.candidate_run_provenance(id).await? else {
                continue;
            };
            if let Some(cohort) = &mut cohort {
                if cohort.recording_id != provenance.recording_id
                    || cohort.candidate_id != provenance.candidate_id
                {
                    return Ok(None);
                }
                if cohort.initialization.is_none() {
                    cohort.initialization = provenance.initialization;
                }
            } else {
                cohort = Some(provenance);
            }
        }
        let Some(CandidateRunProvenance {
            recording_id,
            candidate_id,
            initialization,
        }) = cohort
        else {
            return Ok(None);
        };
        use TranscriptDisposition::*;
        if let Some(initialization) = initialization {
            return Ok(Some(Initialized {
                candidate_id,
                initialization,
            }));
        }
        if let Some(preview) = self
            .queries
            .transcript_candidate(&recording_id)
            .await?
            .filter(|preview| preview.id == candidate_id)
        {
            return Ok(Some(Preview {
                candidate_id,
                base_revision: preview.base_revision,
                state: preview.state,
            }));
        }
        let receipt = self
            .queries
            .candidate_decision(&recording_id, &candidate_id)
            .await?;
        Ok(Some(match receipt {
            Some(receipt) if receipt.decision == CandidateDecision::Accept => Accepted {
                candidate_id,
                receipt,
            },
            Some(receipt) => Discarded {
                candidate_id,
                receipt,
            },
            None => Unresolved { candidate_id },
        }))
    }

    pub async fn original(
        &self,
        recording_id: &str,
    ) -> Result<RecordingOriginal, ReadOriginalTranscriptError> {
        self.queries
            .original_transcript(recording_id)
            .await?
            .ok_or(ReadOriginalTranscriptError::NotFound)
    }

    pub async fn decide_candidate(
        &self,
        input: DecideCandidateInput,
    ) -> Result<CandidateDecisionReceipt, DecideCandidateError> {
        self.writes.decide_candidate(&input).await
    }

    pub async fn restore_original(
        &self,
        input: RestoreOriginalInput,
    ) -> Result<RestoreOriginalResult, RestoreOriginalError> {
        self.writes.restore_original(&input).await
    }
}
