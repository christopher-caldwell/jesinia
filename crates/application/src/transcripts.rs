//! Scoped reads of persisted transcript selections and immutable evidence.

use async_trait::async_trait;
use jesinia_domain::TranscriptSegment;
use serde::Serialize;

use crate::PersistenceError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptAvailability {
    /// No evidence is selected.
    Absent,
    /// Evidence is selected, but it emitted no segments.
    Empty,
    HasSegments,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct TranscriptSelection {
    pub revision: i64,
    /// Recording-wide correction sequence, including edits outside Current.
    pub correction_sequence: i64,
    pub current_ambiguous: bool,
    pub history_ambiguous: bool,
    pub current: TranscriptAvailability,
    pub original: TranscriptAvailability,
}

#[derive(Debug)]
pub struct RecordingOriginal {
    pub selection: TranscriptSelection,
    /// Raw stored segments in reader order. None means Original is unset.
    pub segments: Option<Vec<TranscriptSegment>>,
}

#[async_trait]
pub trait TranscriptSelectionQueries: Send + Sync {
    /// Read a recording's selection and correction context without loading segment bodies.
    async fn transcript_selection(
        &self,
        recording_id: &str,
    ) -> Result<Option<TranscriptSelection>, PersistenceError>;

    /// Read Original alone, with selection context from the same snapshot.
    async fn original_transcript(
        &self,
        recording_id: &str,
    ) -> Result<Option<RecordingOriginal>, PersistenceError>;
}

mod candidates;
pub use candidates::*;

mod cleanup;
pub use cleanup::*;

mod decisions;
pub use decisions::*;

mod retained_edits;
pub use retained_edits::*;
