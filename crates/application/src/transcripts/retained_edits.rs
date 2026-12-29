use parakeet_domain::{
    Correction,
    corrections::{CorrectionEventState, CorrectionState},
};

use super::TranscriptSelection;
use crate::PersistenceError;

pub const RETAINED_CORRECTION_PAGE_SIZE: u32 = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetainedCorrectionScope {
    OutsideCurrent,
    BeforeAccept { candidate_id: String },
    BeforeRestore,
}

#[derive(Debug, Clone)]
pub struct RetainedCorrectionInput {
    pub recording_id: String,
    pub segment_id: String,
    pub selection: TranscriptSelection,
    pub scope: RetainedCorrectionScope,
    /// Offset in newest-first correction history for this exact target.
    pub offset: u32,
}

#[derive(Debug)]
pub struct RetainedCorrectionHistory {
    pub segment_id: String,
    pub original_text: String,
    pub original_speaker_claim: Option<String>,
    pub start_ms: Option<i64>,
    pub resolved: CorrectionState,
    pub speaker_name: Option<String>,
    pub events: Vec<RetainedCorrectionEvent>,
    pub total_events: usize,
    pub offset: u32,
}

#[derive(Debug)]
pub struct RetainedCorrectionEvent {
    pub correction: Correction,
    pub effect: CorrectionEventState,
    pub speaker_name: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReadRetainedCorrectionError {
    #[error("that transcript segment has no saved corrections in this recording")]
    NotFound,
    #[error("the transcript selection or Preview changed")]
    SelectionChanged,
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
}
