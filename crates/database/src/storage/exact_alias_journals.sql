SELECT plan_id, length(CAST(evidence AS BLOB)) <= 524288 AS "bounded!: bool"
FROM owned_audio_removal_intents
WHERE plan_id >= coalesce(?1, '') AND plan_id IS NOT ?1
ORDER BY plan_id LIMIT 8
