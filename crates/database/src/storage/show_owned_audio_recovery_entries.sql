SELECT ordinal, track_id, staging_relative_path, state, updated_at_ms
FROM owned_audio_recovery_entries
WHERE plan_id = ?1
ORDER BY ordinal
LIMIT 17
