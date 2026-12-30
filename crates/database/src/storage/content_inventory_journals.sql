WITH plans AS NOT MATERIALIZED (
    SELECT id FROM owned_audio_removal_plans WHERE recording_id = ?1 LIMIT ?2
), intents AS NOT MATERIALIZED (
    SELECT i.plan_id, i.restored_at_ms, i.released_at_ms
    FROM plans p CROSS JOIN owned_audio_removal_intents i
    WHERE i.plan_id = p.id AND i.recording_id = ?1
), intent_totals AS (
    SELECT count(*) AS total, count(restored_at_ms) AS restored, count(released_at_ms) AS released
    FROM intents
), release_totals AS (
    SELECT count(*) AS total,
        count(*) FILTER (WHERE outcome IS NULL) AS pending,
        count(*) FILTER (WHERE outcome = 'verified_unlink') AS verified,
        count(*) FILTER (WHERE outcome = 'absence_after_intent') AS absent
    FROM (
        SELECT r.outcome FROM intents i
        CROSS JOIN owned_audio_payload_releases r WHERE r.plan_id = i.plan_id LIMIT ?2
    )
)
SELECT json_object(
    'reviewed_plans', (SELECT count(*) FROM plans),
    'intents', i.total,
    'live_intent', json(iif(EXISTS (
        SELECT 1 FROM owned_audio_removal_intents
        WHERE recording_id = ?1 AND restored_at_ms IS NULL AND released_at_ms IS NULL
    ), 'true', 'false')),
    'live_settled_intent', json(iif(EXISTS (
        SELECT 1 FROM owned_audio_removal_intents
        WHERE recording_id = ?1 AND restored_at_ms IS NULL AND released_at_ms IS NULL
            AND settled_at_ms IS NOT NULL
    ), 'true', 'false')),
    'restored_intents', i.restored,
    'released_intents', i.released,
    'recovery_entries', (SELECT count(*) FROM (
        SELECT 1 FROM intents h CROSS JOIN owned_audio_recovery_entries e
        WHERE e.plan_id = h.plan_id LIMIT ?2
    )),
    'release_rows', r.total,
    'pending_release_rows', r.pending,
    'verified_unlinks', r.verified,
    'observed_absences', r.absent
) AS "inventory!: String"
FROM intent_totals i CROSS JOIN release_totals r
