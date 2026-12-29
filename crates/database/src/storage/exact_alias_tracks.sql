SELECT t.id, CASE WHEN json_extract(t.data, '$.id') IS t.id
                  AND json_extract(t.data, '$.recording_id') IS t.recording_id
                  AND (SELECT count(*) FROM json_each(t.data) WHERE key = 'path') = 1
                  AND json_type(t.data, '$.path') = 'text'
                  AND length(CAST(json_extract(t.data, '$.path') AS BLOB)) <= 4096
                 THEN json_extract(t.data, '$.path') END AS "path?: String",
       (json_extract(t.data, '$.path') IS '' AND json_type(t.data, '$.available') IS 'false'
        AND json_extract(t.data, '$.id') IS t.id
        AND json_extract(t.data, '$.recording_id') IS t.recording_id
        AND (SELECT count(*) FROM json_each(t.data) WHERE key = 'path') = 1
        AND EXISTS (
           SELECT 1 FROM owned_audio_removal_intents i
           JOIN owned_audio_recovery_entries e ON e.plan_id = i.plan_id AND e.track_id = t.id
           WHERE i.recording_id = t.recording_id AND i.restored_at_ms IS NULL
             AND i.settled_at_ms IS NOT NULL
             AND json_extract(t.data, '$.provenance.intentional_removal_plan_id') = i.plan_id
       )) AS "cleared!: bool"
FROM tracks t WHERE t.id >= coalesce(?1, '') AND t.id IS NOT ?1
ORDER BY t.id LIMIT 256
