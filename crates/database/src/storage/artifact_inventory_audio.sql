SELECT p.rowid AS "position!: i64", p.id,
       (i.recording_id = ?1 AND length(CAST(i.evidence AS BLOB)) <= 524288) AS "bounded!: bool"
FROM owned_audio_removal_plans p INDEXED BY owned_audio_removal_plans_recording
CROSS JOIN owned_audio_removal_intents i ON i.plan_id = p.id
WHERE p.recording_id = ?1 AND p.rowid > ?2
ORDER BY p.rowid LIMIT ?3
