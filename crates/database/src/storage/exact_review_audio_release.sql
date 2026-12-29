SELECT json_array(r.plan_id, r.ordinal, r.original_parent, r.staging_parent, r.intended_at_ms, r.outcome, r.completed_at_ms) AS "header!: String",
       NULL AS "body?: String",
       coalesce((i.settled_at_ms IS NULL OR r.intended_at_ms < i.settled_at_ms
        OR NOT EXISTS (SELECT 1 FROM owned_audio_recovery_entries e WHERE e.plan_id = i.plan_id AND e.ordinal = r.ordinal AND e.state = 'staged')
        OR (i.released_at_ms IS NOT NULL AND (r.completed_at_ms IS NULL OR r.completed_at_ms > i.released_at_ms))
        OR json_type(r.original_parent, '$.device') IS NOT 'integer' OR json_type(r.original_parent, '$.inode') IS NOT 'integer'
        OR json_type(r.staging_parent, '$.device') IS NOT 'integer' OR json_type(r.staging_parent, '$.inode') IS NOT 'integer'), 0) AS "invalid!: bool"
FROM owned_audio_removal_plans p INDEXED BY owned_audio_removal_plans_recording
CROSS JOIN owned_audio_removal_intents i ON i.plan_id = p.id
CROSS JOIN owned_audio_payload_releases r ON r.plan_id = i.plan_id
WHERE p.recording_id = ?1 ORDER BY p.rowid, r.ordinal
