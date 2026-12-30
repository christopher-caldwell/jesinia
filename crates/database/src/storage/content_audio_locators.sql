SELECT json_object(
    'reference', json_object(
        'recording_id', t.recording_id,
        'track_id', t.id,
        'path', CASE WHEN json_type(t.data, '$.path') = 'text'
            AND length(CAST(json_extract(t.data, '$.path') AS BLOB)) <= ?2
            THEN json_extract(t.data, '$.path') END
    ),
    'source_key', r.source_key,
    'source_kind', r.source_kind,
    'track_kind', CASE WHEN json_type(t.data, '$.kind') = 'text' THEN json_extract(t.data, '$.kind') END,
    'ownership', CASE WHEN json_type(t.data, '$.provenance.ownership') = 'text'
        THEN json_extract(t.data, '$.provenance.ownership') END,
    'saved_size_bytes', CASE WHEN json_type(t.data, '$.size_bytes') = 'integer'
        AND json_extract(t.data, '$.size_bytes') >= 0 THEN json_extract(t.data, '$.size_bytes') END,
    'saved_modified_unix_ms', CASE WHEN json_type(t.data, '$.modified_unix_ms') = 'integer'
        AND json_extract(t.data, '$.modified_unix_ms') >= 0 THEN json_extract(t.data, '$.modified_unix_ms') END,
    'saved_sha256', CASE WHEN json_type(t.data, '$.provenance.content_sha256') = 'text'
        AND length(CAST(json_extract(t.data, '$.provenance.content_sha256') AS BLOB)) = 64
        THEN json_extract(t.data, '$.provenance.content_sha256') END,
    'intentional_removal_plan_id', (
        SELECT i.plan_id FROM owned_audio_removal_intents i
        WHERE i.recording_id = t.recording_id AND i.restored_at_ms IS NULL AND i.settled_at_ms IS NOT NULL
            AND json_extract(t.data, '$.provenance.intentional_removal_plan_id') = i.plan_id
    ),
    'available', json(iif(json_type(t.data, '$.available') = 'true', 'true', 'false'))
) AS "locator!: String"
FROM tracks t
JOIN recordings r ON r.id = t.recording_id
WHERE t.recording_id = ?1
LIMIT ?3
