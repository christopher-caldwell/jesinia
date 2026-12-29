UPDATE owned_audio_removal_intents SET restored_at_ms = max(?3, restoring_at_ms)
WHERE plan_id = ?1 AND reviewed_digest = ?2
    AND restoring_at_ms IS NOT NULL AND restored_at_ms IS NULL
    AND settled_at_ms IS NULL
RETURNING restored_at_ms AS "restored_at_ms!: i64"
