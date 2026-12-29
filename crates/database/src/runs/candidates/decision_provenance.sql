SELECT json_extract(r.data, '$.configuration.meeting_finalization_id') AS "finalization_id: String",
       json_extract(r.data, '$.configuration.meeting_analysis_id') AS "analysis_id: String"
FROM transcript_candidate_sources s
JOIN runs r ON r.recording_id = s.recording_id AND r.id = s.run_id
WHERE s.candidate_id = ?1
ORDER BY s.track_id
LIMIT 1
