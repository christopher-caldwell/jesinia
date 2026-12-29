WITH scoped AS NOT MATERIALIZED (
    SELECT json_extract(data, '$.kind') AS kind,
        json_extract(data, '$.provenance.ownership') AS ownership,
        json_array_length(data, '$.provenance.locator_history') > 0 AS has_history,
        json_type(data, '$.available') = 'true' AS available,
        json_type(data, '$.path') = 'text' AND json_extract(data, '$.path') <> '' AS has_path,
        json_extract(data, '$.path') = '' AND json_type(data, '$.available') = 'false'
            AND EXISTS (
                SELECT 1 FROM owned_audio_removal_intents i
                WHERE i.plan_id = json_extract(t.data, '$.provenance.intentional_removal_plan_id')
                    AND i.recording_id = t.recording_id AND i.settled_at_ms IS NOT NULL
            ) AS removed
    FROM tracks t WHERE t.recording_id = ?1 LIMIT ?2
)
SELECT json_object(
    'tracks', count(*),
    'saved_locators', count(*) FILTER (WHERE has_path),
    'available_locators', count(*) FILTER (WHERE has_path AND available),
    'external_locators', count(*) FILTER (WHERE has_path AND ownership = 'external_read_only'),
    'unknown_ownership_locators', count(*) FILTER (
        WHERE has_path AND coalesce(ownership, '') NOT IN ('external_read_only', 'application_owned')
    ),
    'removed_locators', count(*) FILTER (WHERE removed),
    'playback_tracks', count(*) FILTER (WHERE kind = 'playback'),
    'locator_history_tracks', count(*) FILTER (WHERE has_history)
) AS "inventory!: String"
FROM scoped
