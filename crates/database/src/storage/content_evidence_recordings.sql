WITH page AS MATERIALIZED (
    SELECT id
    FROM recordings
    -- Text IDs sort before the BLOB bound when no exact ID is requested.
    WHERE id >= ?1 AND id IS NOT ?2 AND id <= coalesce(?4, X'FF')
    ORDER BY id
    LIMIT ?3
)
SELECT page.id AS "recording_id!: String",
    json_object(
        'recording_id', page.id,
        'source_key', record.source_key,
        'source_kind', record.source_kind,
        'capture_mode', json_extract(record.metadata, '$.capture_mode'),
        'recorded_at', record.created_at,
        'protected', json(iif(coalesce(p.keep_indefinitely, 0) = 1, 'true', 'false')),
        'transcript_deleted', json(iif(EXISTS (
            SELECT 1 FROM transcript_deletions d WHERE d.recording_id = page.id
              AND d.scope = 'transcript_only' AND d.completed_at_ms IS NOT NULL
        ), 'true', 'false')),
        'current_revision', s.revision,
        'current_ambiguous', json(iif(s.current_ambiguous = 1, 'true', 'false')),
        'imported_current', json(iif(EXISTS (
            SELECT 1 FROM transcript_members m
            WHERE m.recording_id = page.id AND m.slot = 'current' AND m.kind = 'import'
        ), 'true', 'false')),
        'pending_preview_id', c.id,
        'active_run', json(iif(EXISTS (
            SELECT 1 FROM runs r WHERE r.recording_id = page.id AND r.status = 'running'
        ), 'true', 'false')),
        'partial_capture', json(iif(
            json_extract(record.metadata, '$.state') IN ('recovered_partial', 'partial_needs_inspection')
            OR json_array_length(record.metadata, '$.capture.errors') > 0
            OR json_array_length(record.metadata, '$.capture.captureReport.interruptedSources') > 0,
            'true', 'false')),
        'capture_stop', json_extract(record.metadata, '$.capture.stop_reason'),
        'microphone_requested', json(iif(json_extract(record.metadata, '$.capture.requestedMicrophoneUID') IS NOT NULL, 'true', 'false')),
        'system_requested', json(iif(json_extract(record.metadata, '$.capture.requestedSystemAudio') = 1, 'true', 'false')),
        'finalization_status', CASE WHEN json_extract(record.metadata, '$.meeting_finalization') IS NOT NULL
            THEN CASE WHEN json_type(record.metadata, '$.meeting_finalization.status') = 'text'
                THEN json_extract(record.metadata, '$.meeting_finalization.status') ELSE '?' END END,
        'finalization_failures', json(iif(json_array_length(record.metadata, '$.meeting_finalization.failures') > 0, 'true', 'false')),
        'finalization_track_ids', CASE WHEN json_array_length(record.metadata, '$.meeting_finalization.track_ids') <= 16
            THEN json_extract(record.metadata, '$.meeting_finalization.track_ids') END,
        'needs_analysis', json(iif(json_extract(record.metadata, '$.meeting_finalization.speaker_analysis') IS NOT NULL, 'true', 'false')),
        'analysis_status', CASE WHEN json_extract(record.metadata, '$.meeting_analysis') IS NOT NULL
            THEN CASE WHEN json_type(record.metadata, '$.meeting_analysis.status') = 'text'
                THEN json_extract(record.metadata, '$.meeting_analysis.status') ELSE '?' END END
    ) AS "facts!: String"
FROM page
CROSS JOIN recordings record ON record.id = page.id
LEFT JOIN content_protection p ON p.recording_id = page.id
LEFT JOIN transcript_state s ON s.recording_id = page.id
LEFT JOIN transcript_candidates c ON c.recording_id = page.id
ORDER BY page.id
