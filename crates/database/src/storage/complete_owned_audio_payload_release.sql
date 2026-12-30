UPDATE owned_audio_payload_releases
SET outcome = ?4, completed_at_ms = max(?5, intended_at_ms)
WHERE plan_id = ?1 AND ordinal = ?2 AND intended_at_ms = ?3 AND outcome IS NULL
RETURNING completed_at_ms AS "completed_at_ms!: i64"
