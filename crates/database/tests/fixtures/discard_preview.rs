use std::sync::Arc;

use parakeet_application::transcripts::{
    CandidateDecision, DecideCandidateError, DecideCandidateInput, TranscriptDecisionService,
    TranscriptSelectionQueries,
};
use parakeet_database::SqliteStore;

pub(super) async fn discard_preview(
    store: &SqliteStore,
    recording_id: &str,
    candidate_id: &str,
) -> bool {
    let selection = store
        .transcript_selection(recording_id)
        .await
        .unwrap()
        .unwrap();
    let store = Arc::new(store.clone());
    let service = TranscriptDecisionService::new(store.clone(), store);
    match service
        .decide_candidate(DecideCandidateInput {
            recording_id: recording_id.into(),
            candidate_id: candidate_id.into(),
            expected_revision: selection.revision,
            decision: CandidateDecision::Discard,
        })
        .await
    {
        Ok(_) => true,
        Err(DecideCandidateError::CandidateChanged) => false,
        Err(error) => panic!("discard failed: {error}"),
    }
}
