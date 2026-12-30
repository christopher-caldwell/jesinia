UPDATE owned_audio_removal_intents
SET released_at_ms = (
    SELECT max(completed_at_ms) FROM owned_audio_payload_releases WHERE plan_id = ?1
)
WHERE plan_id = ?1 AND reviewed_digest = ?2 AND settled_at_ms IS NOT NULL AND released_at_ms IS NULL
    AND NOT EXISTS (
        SELECT 1 FROM owned_audio_recovery_entries e
        LEFT JOIN owned_audio_payload_releases r ON r.plan_id = e.plan_id AND r.ordinal = e.ordinal
        WHERE e.plan_id = ?1 AND r.outcome IS NULL
    )
RETURNING released_at_ms AS "released_at_ms!: i64"
