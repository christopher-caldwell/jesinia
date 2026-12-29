UPDATE owned_audio_removal_intents SET settled_at_ms = max(?3, intended_at_ms)
WHERE plan_id = ?1 AND reviewed_digest = ?2
    AND restoring_at_ms IS NULL AND restored_at_ms IS NULL AND settled_at_ms IS NULL
    AND NOT EXISTS (
        SELECT 1 FROM owned_audio_recovery_entries
        WHERE plan_id = ?1 AND state <> 'staged'
    )
RETURNING settled_at_ms AS "settled_at_ms!: i64"
