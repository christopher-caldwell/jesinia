SELECT recording_id, reviewed_digest, evidence, intended_at_ms, restoring_at_ms, restored_at_ms, settled_at_ms, released_at_ms
FROM owned_audio_removal_intents
WHERE plan_id = ?1
