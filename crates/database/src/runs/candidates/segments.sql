SELECT s.data AS "data?"
FROM transcript_candidate_sources owner
LEFT JOIN segments s ON s.recording_id = owner.recording_id AND s.run_id = owner.run_id
WHERE owner.candidate_id = ?1 AND owner.track_id = ?2 AND owner.run_id = ?3
