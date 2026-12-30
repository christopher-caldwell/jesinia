WITH scoped AS NOT MATERIALIZED (
    SELECT kind, status,
        coalesce(json_type(data, '$.configuration') <> 'null', 0) AS configuration_present,
        coalesce(json_type(data, '$.result') <> 'null', 0) AS result_present,
        coalesce(json_type(data, '$.result.raw') <> 'null', 0) AS raw_present
    FROM runs WHERE recording_id = ?1 ORDER BY id LIMIT ?2
)
SELECT json_object(
    'runs', count(*),
    'configuration_envelopes', count(*) FILTER (WHERE configuration_present),
    'result_envelopes', count(*) FILTER (WHERE result_present),
    'raw_result_envelopes', count(*) FILTER (WHERE raw_present),
    'transcript_attempts', count(*) FILTER (WHERE kind = 'transcription'),
    'diarization_attempts', count(*) FILTER (WHERE kind = 'diarization'),
    'failed_or_interrupted', count(*) FILTER (WHERE status IN ('failed', 'interrupted')),
    'activity_recorded', json(iif(
        EXISTS (SELECT 1 FROM runs WHERE recording_id = ?1 AND status = 'running'), 'true', 'false'))
) AS "inventory!: String"
FROM scoped
