SELECT id, recording_id, json_extract(data, '$.path') AS "path!: String"
FROM tracks
WHERE NOT EXISTS (
    SELECT 1 FROM owned_audio_removal_intents i
    WHERE i.recording_id = tracks.recording_id AND i.restored_at_ms IS NULL
        AND i.settled_at_ms IS NOT NULL
        AND json_extract(tracks.data, '$.provenance.intentional_removal_plan_id') = i.plan_id
)
ORDER BY id
