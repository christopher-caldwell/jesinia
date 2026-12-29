SELECT COALESCE(
    (SELECT plan_id FROM owned_audio_removal_intents
     WHERE recording_id = ?1 AND restored_at_ms IS NULL AND released_at_ms IS NULL),
    (SELECT plan_id FROM owned_audio_removal_intents
     WHERE recording_id = ?1 AND restored_at_ms IS NULL AND settled_at_ms IS NOT NULL
     LIMIT 1)
) AS "plan_id?: String"
