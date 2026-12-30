UPDATE owned_audio_removal_plans
SET cancelled_at_ms = ?2
WHERE id = ?1 AND cancelled_at_ms IS NULL
    AND NOT EXISTS (
        SELECT 1 FROM owned_audio_removal_intents i
        WHERE (i.recording_id = owned_audio_removal_plans.recording_id AND i.restored_at_ms IS NULL AND i.released_at_ms IS NULL)
            OR i.plan_id = owned_audio_removal_plans.id
    )
RETURNING id
