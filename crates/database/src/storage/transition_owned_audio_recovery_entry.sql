UPDATE owned_audio_recovery_entries
SET state = ?6, updated_at_ms = ?7
WHERE plan_id = ?1 AND ordinal = ?2 AND track_id = ?3
    AND state = ?4 AND updated_at_ms = ?5
    AND EXISTS (SELECT 1 FROM owned_audio_removal_intents i
        WHERE i.plan_id = ?1 AND i.restoring_at_ms IS NULL AND i.settled_at_ms IS NULL)
RETURNING ordinal
