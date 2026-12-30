SELECT decision, expected_revision, resulting_revision, finalization_id, analysis_id, run_ids
FROM transcript_candidate_decisions
WHERE recording_id = ?1 AND candidate_id = ?2
