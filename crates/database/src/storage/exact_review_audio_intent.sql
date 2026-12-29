SELECT json_array(i.plan_id, i.recording_id, i.reviewed_digest, i.intended_at_ms, i.restoring_at_ms, i.restored_at_ms, i.settled_at_ms, i.released_at_ms) AS "header!: String",
       i.evidence AS "body?: String",
       coalesce(((i.recording_id IS NOT p.recording_id OR i.reviewed_digest IS NOT p.digest OR i.evidence IS NOT p.evidence OR p.cancelled_at_ms IS NOT NULL)), 0) AS "invalid!: bool"
FROM owned_audio_removal_plans p INDEXED BY owned_audio_removal_plans_recording
CROSS JOIN owned_audio_removal_intents i ON i.plan_id = p.id
WHERE p.recording_id = ?1 ORDER BY p.rowid
