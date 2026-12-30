SELECT count(*) AS "total!: i64"
FROM transcript_candidate_sources p
JOIN segments s ON s.recording_id = p.recording_id AND s.run_id = p.run_id
WHERE p.candidate_id = ?1
