//! A comparison the user asks for on one candidate. It reads verified clips and
//! saves nothing: extraction and run storage belong to the caller.
use super::*;
use crate::processing::EmbeddingOutput;
pub use jesinia_domain::recognition::{ExcludedReferences, ReviewComparison, ReviewUnresolved};
use jesinia_domain::recognition::{ReviewCandidate, compare_for_review};

#[derive(Debug, Clone)]
pub struct CompareForReviewInput {
    pub recording_id: String,
    pub track_id: String,
    /// Times on the source. The speech must hold one voice without overlap.
    pub start_ms: i64,
    pub end_ms: i64,
    /// The embedding of exactly that interval.
    pub embedding: EmbeddingOutput,
}
operation_error!(CompareForReviewError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});

impl SpeakerService {
    pub async fn compare_for_review(
        &self,
        input: CompareForReviewInput,
    ) -> Result<ReviewComparison, CompareForReviewError> {
        let detail = self
            .library
            .detail(&input.recording_id)
            .await?
            .ok_or_else(|| CompareForReviewError::NotFound(input.recording_id.clone()))?;
        let track = detail
            .tracks
            .iter()
            .find(|track| track.id == input.track_id)
            .ok_or_else(|| CompareForReviewError::NotFound(input.track_id.clone()))?;
        let offsets = detail
            .tracks
            .iter()
            .filter_map(|track| Some((track.id.clone(), track.meeting_offset_ms()?)))
            .collect();
        let references = self.queries.examples(None).await?;
        let domain = capture_domain(track);
        Ok(compare_for_review(
            ReviewCandidate {
                recording_id: &input.recording_id,
                track_id: &input.track_id,
                capture_domain: &domain,
                start_ms: input.start_ms,
                end_ms: input.end_ms,
                model: &input.embedding.model,
                revision: &input.embedding.revision,
                vector: &input.embedding.vector,
            },
            &offsets,
            &references,
        )?)
    }
}
