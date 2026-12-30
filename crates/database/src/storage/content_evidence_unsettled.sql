SELECT json_object(
    'status', r.status,
    'candidate_id', CASE WHEN json_type(r.data, '$.configuration.transcript_candidate.candidate_id') = 'text'
        THEN json_extract(r.data, '$.configuration.transcript_candidate.candidate_id') END,
    'decided', json(iif(d.candidate_id IS NOT NULL, 'true', 'false'))
) AS "fact!: String"
FROM runs r
LEFT JOIN transcript_candidate_decisions d ON d.recording_id = r.recording_id
    AND d.candidate_id = json_extract(r.data, '$.configuration.transcript_candidate.candidate_id')
WHERE r.recording_id = ?1 AND r.status IN ('failed', 'interrupted')
LIMIT ?2
