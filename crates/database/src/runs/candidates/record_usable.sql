UPDATE transcript_candidate_sources SET usable_full_source = 1
WHERE candidate_id = ?1 AND track_id = ?2 AND run_id = ?3
