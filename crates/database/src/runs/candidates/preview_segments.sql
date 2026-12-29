SELECT s.data AS "data!: String"
FROM transcript_candidate_sources p
JOIN segments s ON s.recording_id = p.recording_id AND s.run_id = p.run_id
WHERE p.candidate_id = ?1
ORDER BY p.track_id, coalesce(s.start_ms, 9223372036854775807),
         json_extract(s.data, '$.track_id'), s.ordinal, s.id
LIMIT ?2 OFFSET ?3
