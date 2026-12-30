SELECT json_array(e.plan_id, e.ordinal, e.track_id, e.staging_relative_path, e.state, e.updated_at_ms) AS "header!: String",
       NULL AS "body?: String",
       coalesce((e.staging_relative_path IS NOT '.owned-audio-recovery/' || e.plan_id || '/files/' || e.ordinal
        OR e.track_id IS NOT json_extract(i.evidence, '$.tracks[' || e.ordinal || '].track_id')), 0) AS "invalid!: bool"
FROM owned_audio_removal_plans p INDEXED BY owned_audio_removal_plans_recording
CROSS JOIN owned_audio_removal_intents i ON i.plan_id = p.id
CROSS JOIN owned_audio_recovery_entries e ON e.plan_id = i.plan_id
WHERE p.recording_id = ?1 ORDER BY p.rowid, e.ordinal
