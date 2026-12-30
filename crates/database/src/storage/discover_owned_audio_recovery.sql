SELECT plan_id, recording_id, intended_at_ms
FROM owned_audio_removal_intents
WHERE restored_at_ms IS NULL AND released_at_ms IS NULL AND plan_id >= ?1 AND plan_id IS NOT ?2
ORDER BY plan_id
LIMIT ?3
