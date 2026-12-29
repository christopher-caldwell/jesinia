INSERT INTO owned_audio_payload_releases (plan_id, ordinal, original_parent, staging_parent, intended_at_ms)
SELECT i.plan_id, e.ordinal, ?4, ?5, max(?6, i.settled_at_ms)
FROM owned_audio_removal_intents i
JOIN owned_audio_recovery_entries e ON e.plan_id = i.plan_id AND e.ordinal = ?3
WHERE i.plan_id = ?1 AND i.reviewed_digest = ?2 AND i.settled_at_ms IS NOT NULL
    AND i.released_at_ms IS NULL AND e.state = 'staged'
    AND NOT EXISTS (
        SELECT 1 FROM owned_audio_recovery_entries p
        LEFT JOIN owned_audio_payload_releases r ON r.plan_id = p.plan_id AND r.ordinal = p.ordinal
        WHERE p.plan_id = i.plan_id AND p.ordinal < e.ordinal AND r.outcome IS NULL
    )
ON CONFLICT (plan_id, ordinal) DO NOTHING
RETURNING intended_at_ms
