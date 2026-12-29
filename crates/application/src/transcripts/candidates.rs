use crate::{PersistenceError, processing::RunProcessingInput};
use async_trait::async_trait;
use parakeet_domain::{ProcessingRun, TranscriptSegment};
use serde::{Deserialize, Serialize};

pub const TRANSCRIPT_CANDIDATE_KEY: &str = "transcript_candidate";

#[derive(Clone, Debug)]
pub struct CreateTranscriptCandidate {
    pub recording_id: String,
    pub expected_revision: i64,
    pub track_ids: Vec<String>,
    pub model: String,
    pub model_revision: String,
}

/// Permanent provenance on a run. The temporary source slot holds the current
/// attempt's run ID. Older attempts keep their provenance after retry/discard.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateRunOwner {
    pub candidate_id: String,
    pub track_id: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct TranscriptCandidate {
    pub id: String,
    pub recording_id: String,
    pub base_revision: i64,
    pub model: String,
    pub model_revision: String,
    pub whole_recording: bool,
    pub sources: Vec<CandidateSource>,
    pub state: CandidateState,
}

#[derive(Clone, Debug, Serialize)]
pub struct CandidateSource {
    pub track_id: String,
    pub run_id: Option<String>,
    pub status: Option<String>,
    pub usable_full_source: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateState {
    Staging,
    Ineligible,
    Ready,
    Stale,
}

pub fn candidate_state(
    fresh: bool,
    whole_recording: bool,
    sources: &[CandidateSource],
) -> CandidateState {
    if !fresh {
        CandidateState::Stale
    } else if sources.iter().any(|source| {
        matches!(
            source.status.as_deref(),
            None | Some("running" | "failed" | "interrupted")
        )
    }) {
        CandidateState::Staging
    } else if whole_recording
        && !sources.is_empty()
        && sources.iter().all(|source| {
            source.status.as_deref() == Some("completed") && source.usable_full_source
        })
    {
        CandidateState::Ready
    } else {
        CandidateState::Ineligible
    }
}

/// Evaluate source evidence only after ownership and pinned request validation.
pub fn usable_candidate_source(
    request: &RunProcessingInput,
    run: &ProcessingRun,
    segments: &[TranscriptSegment],
) -> bool {
    request.start_ms == 0
        && request.duration_ms.is_none()
        && !request.word_timestamps
        && run.status == "completed"
        && run.completed_at.is_some()
        && run.error.is_none()
        && run.configuration["cancellation_requested_at"].is_null()
        && segments
            .iter()
            .any(|segment| !segment.text.trim().is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateSettlement {
    Staged(CandidateState),
    Initialized { revision: i64 },
}

#[derive(Debug, thiserror::Error)]
pub enum TranscriptCandidateError {
    #[error("recording or transcript candidate not found")]
    NotFound,
    #[error("transcript candidate conflict: {0}")]
    Conflict(&'static str),
    #[error("invalid transcript candidate input: {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentCandidatePublication {
    pub revision: i64,
    pub current_revision: i64,
    pub finalization_id: Option<String>,
}

#[async_trait]
pub trait TranscriptCandidateQueries: Send + Sync {
    /// Read metadata and latest attempt references from one snapshot.
    async fn transcript_candidate(
        &self,
        recording_id: &str,
    ) -> Result<Option<TranscriptCandidate>, PersistenceError>;

    /// Prove that this candidate initialized both slots and still owns Current.
    async fn current_candidate_publication(
        &self,
        recording_id: &str,
        candidate_id: &str,
    ) -> Result<Option<CurrentCandidatePublication>, PersistenceError>;

    /// Read raw staged segments for the named current attempt. None means that
    /// the candidate or attempt is no longer attached. Run details are available
    /// through ProcessingQueries, including after a retry or discard.
    async fn candidate_run_segments(
        &self,
        owner: &CandidateRunOwner,
        run_id: &str,
    ) -> Result<Option<Vec<TranscriptSegment>>, PersistenceError>;
}

#[async_trait]
pub trait TranscriptCandidateWrites: Send + Sync {
    async fn create_transcript_candidate(
        &self,
        input: &CreateTranscriptCandidate,
    ) -> Result<TranscriptCandidate, TranscriptCandidateError>;

    /// Reserve and attach the first attempt atomically under its run lease.
    /// A rejected start leaves no empty reservation behind.
    async fn create_and_start_candidate_run(
        &self,
        input: &CreateTranscriptCandidate,
        run: &ProcessingRun,
    ) -> Result<(CandidateRunOwner, ProcessingRun), TranscriptCandidateError>;

    /// Caller holds the existing processing lease for the new run ID. Supply
    /// the exact prior attempt for retries, after failed/interrupted settlement.
    /// The returned run contains the persisted ownership and retry provenance.
    async fn start_candidate_run(
        &self,
        owner: &CandidateRunOwner,
        run: &ProcessingRun,
        retry_of: Option<&str>,
    ) -> Result<ProcessingRun, TranscriptCandidateError>;

    /// Commits terminal evidence and any first publication together. The stored
    /// run owns request metadata. Only terminal status/result/error/time and
    /// validated source segments are taken from the completion.
    async fn finish_candidate_run(
        &self,
        owner: &CandidateRunOwner,
        run: &ProcessingRun,
        segments: &[TranscriptSegment],
    ) -> Result<CandidateSettlement, TranscriptCandidateError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn coverage_and_freshness_gate_candidate_readiness() {
        let source = CandidateSource {
            track_id: "mic".into(),
            run_id: Some("attempt".into()),
            status: Some("completed".into()),
            usable_full_source: true,
        };
        let ready = std::slice::from_ref(&source);
        assert_eq!(candidate_state(true, true, ready), CandidateState::Ready);
        assert_eq!(candidate_state(false, true, ready), CandidateState::Stale);
        assert_eq!(
            candidate_state(true, false, ready),
            CandidateState::Ineligible
        );
        let pending = CandidateSource {
            run_id: None,
            status: None,
            usable_full_source: false,
            ..source.clone()
        };
        assert_eq!(
            candidate_state(true, true, &[source, pending]),
            CandidateState::Staging
        );
    }

    #[test]
    fn only_nonblank_full_uncancelled_source_evidence_is_usable() {
        let mut request = RunProcessingInput {
            recording_id: "recording".into(),
            track_id: "mic".into(),
            model: "model".into(),
            start_ms: 0,
            duration_ms: None,
            word_timestamps: false,
        };
        let mut run = ProcessingRun {
            id: "attempt".into(),
            recording_id: request.recording_id.clone(),
            kind: "transcription".into(),
            model: request.model.clone(),
            model_revision: "1".into(),
            status: "completed".into(),
            started_at: "start".into(),
            completed_at: Some("end".into()),
            configuration: json!({}),
            result: json!(null),
            error: None,
        };
        let mut segment = TranscriptSegment {
            id: "segment".into(),
            recording_id: run.recording_id.clone(),
            run_id: run.id.clone(),
            track_id: Some(request.track_id.clone()),
            ordinal: 0,
            start_ms: None,
            end_ms: None,
            text: "\u{2003}".into(),
            speaker_claim: None,
            evidence: json!(null),
        };
        assert!(!usable_candidate_source(
            &request,
            &run,
            std::slice::from_ref(&segment)
        ));
        segment.text = "words".into();
        let segments = &[segment];
        assert!(usable_candidate_source(&request, &run, segments));
        request.duration_ms = Some(10);
        assert!(!usable_candidate_source(&request, &run, segments));
        request.duration_ms = None;
        request.word_timestamps = true;
        assert!(!usable_candidate_source(&request, &run, segments));
        request.word_timestamps = false;
        run.configuration["cancellation_requested_at"] = json!("cancelled");
        assert!(!usable_candidate_source(&request, &run, segments));
    }
}
