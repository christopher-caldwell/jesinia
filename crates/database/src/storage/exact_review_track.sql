SELECT json_array(t.id, t.recording_id) AS "header!: String",
       t.data AS "body?: String",
       coalesce((json_type(t.data) IS NOT 'object'
        OR (json_type(t.data, '$.id') IS NOT NULL AND json_extract(t.data, '$.id') IS NOT t.id)
        OR (json_type(t.data, '$.recording_id') IS NOT NULL AND json_extract(t.data, '$.recording_id') IS NOT t.recording_id)
        OR (json_extract(t.data, '$.provenance.intentional_removal_plan_id') IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM owned_audio_removal_intents i
                WHERE i.recording_id = t.recording_id
                  AND i.plan_id = json_extract(t.data, '$.provenance.intentional_removal_plan_id')
                  AND i.restored_at_ms IS NULL AND i.settled_at_ms IS NOT NULL
                  AND EXISTS (SELECT 1 FROM owned_audio_recovery_entries e
                      WHERE e.plan_id = i.plan_id AND e.track_id = t.id)))), 0) AS "invalid!: bool"
FROM tracks t INDEXED BY tracks_recording WHERE t.recording_id = ?1 ORDER BY t.rowid
