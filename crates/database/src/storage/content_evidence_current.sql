SELECT json_object(
    'run_id', m.source_id,
    'source_track_id', CASE WHEN json_type(r.data, '$.configuration.transcript_candidate.track_id') = 'text'
        THEN json_extract(r.data, '$.configuration.transcript_candidate.track_id') END,
    'request_track_id', CASE WHEN json_type(r.data, '$.configuration.request.track_id') = 'text'
        THEN json_extract(r.data, '$.configuration.request.track_id') END,
    'candidate_id', CASE WHEN json_type(r.data, '$.configuration.transcript_candidate.candidate_id') = 'text'
        THEN json_extract(r.data, '$.configuration.transcript_candidate.candidate_id') END,
    'completed_at', CASE WHEN json_type(r.data, '$.completed_at') = 'text' THEN json_extract(r.data, '$.completed_at') END,
    'full_completion', json(iif(
        r.kind = 'transcription' AND r.status = 'completed'
        AND json_extract(r.data, '$.status') = 'completed'
        AND json_extract(r.data, '$.id') = m.source_id
        AND json_extract(r.data, '$.recording_id') = m.recording_id
        AND json_extract(r.data, '$.configuration.ownership_protocol') = 'file-lock-v1'
        AND json_extract(r.data, '$.configuration.control_protocol') = 'processing-control-v1'
        AND json_extract(r.data, '$.configuration.request.recording_id') = m.recording_id
        AND json_extract(r.data, '$.configuration.track.id')
            IS json_extract(r.data, '$.configuration.transcript_candidate.track_id')
        AND json_type(r.data, '$.configuration.request.start_ms') IS 'integer'
        AND json_extract(r.data, '$.configuration.request.start_ms') IS 0
        AND json_type(r.data, '$.configuration.request.duration_ms') IS 'null'
        AND json_type(r.data, '$.configuration.request.word_timestamps') IS 'false'
        AND json_extract(r.data, '$.error') IS NULL
        AND json_extract(r.data, '$.configuration.cancellation_requested_at') IS NULL,
        'true', 'false')),
    'has_segments', json(iif(EXISTS (
        SELECT 1 FROM segments s WHERE s.recording_id = m.recording_id AND s.run_id = m.source_id
    ), 'true', 'false')),
    'decision', d.decision,
    'decision_revision', d.resulting_revision,
    'decision_runs', json(CASE WHEN json_array_length(d.run_ids) <= 16 THEN d.run_ids END),
    'initialization', CASE
        WHEN json_extract(r.data, '$.configuration.transcript_initialization') IS NULL THEN NULL
        WHEN json_array_length(r.data, '$.configuration.transcript_initialization.run_ids') <= 16
            THEN json_object(
                'revision', json_extract(r.data, '$.configuration.transcript_initialization.revision'),
                'run_ids', json_extract(r.data, '$.configuration.transcript_initialization.run_ids')
            )
        ELSE '?' END
) AS "fact!: String"
FROM transcript_members m
LEFT JOIN runs r ON r.recording_id = m.recording_id AND r.id = m.source_id
LEFT JOIN transcript_candidate_decisions d ON d.recording_id = m.recording_id
    AND d.candidate_id = json_extract(r.data, '$.configuration.transcript_candidate.candidate_id')
WHERE m.recording_id = ?1 AND m.slot = 'current' AND m.kind = 'run'
LIMIT ?2
