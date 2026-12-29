SELECT recording_id, id AS track_id,
       CASE WHEN json_type(data, '$.path') = 'text'
           AND length(CAST(json_extract(data, '$.path') AS BLOB)) <= ?1 THEN json_extract(data, '$.path')
       END AS "path?: String"
FROM tracks
WHERE id >= ?2 AND id IS NOT ?3
    AND NOT EXISTS (
        SELECT 1 FROM owned_audio_removal_intents i
        WHERE i.recording_id = tracks.recording_id AND i.restored_at_ms IS NULL
            AND i.settled_at_ms IS NOT NULL
            AND json_extract(tracks.data, '$.provenance.intentional_removal_plan_id') = i.plan_id
    )
ORDER BY id
LIMIT ?4
