SELECT ordinal, original_parent, staging_parent, intended_at_ms, outcome, completed_at_ms
FROM owned_audio_payload_releases
WHERE plan_id = ?1
ORDER BY ordinal
LIMIT 17
