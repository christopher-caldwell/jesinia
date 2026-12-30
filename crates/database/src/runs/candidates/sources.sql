SELECT s.track_id, s.run_id, r.status AS "status?",
       s.usable_full_source AS "usable_full_source!: bool"
FROM transcript_candidate_sources s
LEFT JOIN runs r ON r.recording_id = s.recording_id AND r.id = s.run_id
WHERE s.candidate_id = ?1
ORDER BY s.track_id
