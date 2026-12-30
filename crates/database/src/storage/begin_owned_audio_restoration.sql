UPDATE owned_audio_removal_intents SET restoring_at_ms = ?3
WHERE plan_id = ?1 AND reviewed_digest = ?2 AND restoring_at_ms IS NULL
    AND settled_at_ms IS NULL
RETURNING plan_id
