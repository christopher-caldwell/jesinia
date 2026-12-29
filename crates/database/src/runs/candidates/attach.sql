UPDATE transcript_candidate_sources
SET run_id = ?3, usable_full_source = 0
WHERE candidate_id = ?1 AND track_id = ?2
