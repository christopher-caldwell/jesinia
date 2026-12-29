SELECT p.recording_id, p.evidence, p.digest, p.cancelled_at_ms,
    i.plan_id AS "reserved_plan_id?: String",
    h.restored_at_ms AS "restored_at_ms?: i64",
    h.settled_at_ms AS "settled_at_ms?: i64"
FROM owned_audio_removal_plans p
LEFT JOIN owned_audio_removal_intents i ON i.recording_id = p.recording_id AND i.restored_at_ms IS NULL AND i.released_at_ms IS NULL
LEFT JOIN owned_audio_removal_intents h ON h.plan_id = p.id
WHERE p.id = ?1
