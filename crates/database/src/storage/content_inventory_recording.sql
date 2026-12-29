SELECT json_object(
    'source', CASE
        WHEN json_extract(r.metadata, '$.origin') = 'macparakeet_database_read_only' THEN 'legacy_catalog'
        WHEN json_type(r.metadata, '$.source_folder') = 'text' THEN 'artifact_folder'
        WHEN r.source_kind = 'dictation' OR json_extract(r.metadata, '$.capture_mode') = 'dictation' THEN 'dictation'
        WHEN r.source_key GLOB 'parakeet:capture:*' THEN 'native_capture'
        WHEN r.source_key GLOB 'youtube:*' THEN 'downloaded_media'
        WHEN r.source_kind = 'file' THEN 'external_file'
        ELSE 'other' END,
    'original_snapshot', json(iif(
        CASE json_type(r.original)
            WHEN 'object' THEN EXISTS (SELECT 1 FROM json_each(r.original) LIMIT 1)
            WHEN 'array' THEN json_array_length(r.original) > 0
            WHEN 'null' THEN 0 ELSE 1 END, 'true', 'false')),
    'recognized_transcript_envelope', json(iif(
        coalesce(json_type(r.original, '$.transcript') <> 'null', 0)
        OR coalesce(json_type(r.original, '$.cleanTranscript') <> 'null', 0)
        OR coalesce(json_type(r.original, '$.rawTranscript') <> 'null', 0)
        OR coalesce(json_type(r.original, '$.transcriptSegments') <> 'null', 0)
        OR coalesce(json_type(r.original, '$.diarizationSegments') <> 'null', 0),
        'true', 'false')),
    'recording_metadata', json(iif(
        json_type(r.metadata) NOT IN ('object', 'array', 'null')
        OR EXISTS (SELECT 1 FROM json_each(r.metadata) WHERE json_type(r.metadata) IN ('object', 'array') LIMIT 1),
        'true', 'false')),
    'source_title', json(iif(r.source_title <> '', 'true', 'false')),
    'user_title', json(iif(r.title_override IS NOT NULL, 'true', 'false')),
    'generated_title', json(iif(r.generated_title IS NOT NULL, 'true', 'false')),
    'finalization_checkpoint', json(iif(coalesce(json_type(r.metadata, '$.meeting_finalization') <> 'null', 0), 'true', 'false')),
    'analysis_checkpoint', json(iif(coalesce(json_type(r.metadata, '$.meeting_analysis') <> 'null', 0), 'true', 'false')),
    'analysis_history', json(iif(coalesce(json_type(r.metadata, '$.analysis_history') <> 'null', 0), 'true', 'false')),
    'unfinished_workflow', json(iif(
        (coalesce(json_type(r.metadata, '$.meeting_finalization') <> 'null', 0)
            AND json_extract(r.metadata, '$.meeting_finalization.status') IS NOT 'completed')
        OR (coalesce(json_type(r.metadata, '$.meeting_analysis') <> 'null', 0)
            AND json_extract(r.metadata, '$.meeting_analysis.status') IS NOT 'completed'),
        'true', 'false')),
    'partial_capture_recorded', json(iif(
        json_extract(r.metadata, '$.state') IN ('recovered_partial', 'partial_needs_inspection')
        OR json_array_length(r.metadata, '$.capture.errors') > 0
        OR json_array_length(r.metadata, '$.capture.captureReport.interruptedSources') > 0,
        'true', 'false')),
    'capture_exclusion', (SELECT state FROM capture_recovery_exclusions WHERE recording_id = r.id)
) AS "inventory!: String"
FROM recordings r
WHERE r.id = ?1
