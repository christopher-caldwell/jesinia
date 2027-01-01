SELECT
    (
        SELECT id FROM rematch_passes
        WHERE recording_id = ?1
        ORDER BY sequence DESC
        LIMIT 1
    ) AS "latest_pass_id?: String",
    (
        SELECT profile_id FROM rematch_outcomes
        WHERE pass_id = ?2 AND segment_id = ?3
        ORDER BY ordinal
        LIMIT 1
    ) AS "proposed_profile_id?: String",
    (
        SELECT data FROM rematch_outcomes
        WHERE pass_id = ?2 AND segment_id = ?3
        ORDER BY ordinal
        LIMIT 1
    ) AS "outcome_data?: String"
