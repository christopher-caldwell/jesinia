SELECT p.id, p.recording_id, p.evidence, p.digest, p.cancelled_at_ms,
       i.plan_id IS NOT NULL AS "has_intent!: bool",
       (SELECT count(*) FROM owned_audio_recovery_entries e WHERE e.plan_id = p.id) AS "entries!: i64",
       (SELECT count(*) FROM owned_audio_payload_releases r WHERE r.plan_id = p.id AND r.outcome IS NOT NULL) AS "complete_releases!: i64",
       i.released_at_ms AS "released_at_ms?: i64"
FROM owned_audio_removal_plans p INDEXED BY owned_audio_removal_plans_recording
LEFT JOIN owned_audio_removal_intents i ON i.plan_id = p.id
WHERE p.recording_id = ?1 ORDER BY p.rowid
