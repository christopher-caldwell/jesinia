-- Reuse the same streaming aggregates for bounded sampling and exact reads.
-- Each aggregate yields one row; limited parent subqueries are consumed once.
WITH segment_totals AS (
    SELECT count(*) AS total,
        count(*) FILTER (WHERE s.speaker_claim) AS speaker_claims,
        count(*) FILTER (WHERE s.run_id = 'import:' || ?1) AS imported,
        count(*) FILTER (WHERE NOT EXISTS (
            SELECT 1 FROM transcript_members m
            WHERE m.recording_id = ?1 AND m.slot = 'current' AND m.kind = 'import' AND m.source_id = s.id
        ) AND NOT EXISTS (
            SELECT 1 FROM transcript_members m
            WHERE m.recording_id = ?1 AND m.slot = 'current' AND m.kind = 'run' AND m.source_id = s.run_id
        )) AS outside_current
    FROM (
        SELECT id, run_id, json_type(data, '$.speaker_claim') = 'text' AS speaker_claim
        FROM segments WHERE recording_id = ?1 ORDER BY id LIMIT ?2
    ) s
), correction_totals AS (
    SELECT count(*) AS total,
        count(*) FILTER (WHERE action = 'undo') AS undo_rows,
        count(*) FILTER (WHERE action = 'unknown') AS manual_unknown_rows,
        count(*) FILTER (WHERE profile_id IS NOT NULL) AS profile_linked
    FROM (
        SELECT c.profile_id, json_extract(c.data, '$.action') AS action
        FROM (SELECT id FROM segments WHERE recording_id = ?1 ORDER BY id LIMIT ?2) s
        CROSS JOIN corrections c WHERE c.segment_id = s.id LIMIT ?2
    )
), candidate_totals AS (
    SELECT count(*) AS total, count(run_id) AS attempts FROM (
        SELECT s.run_id FROM transcript_candidates c
        CROSS JOIN transcript_candidate_sources s
        WHERE c.recording_id = ?1 AND s.candidate_id = c.id AND s.recording_id = ?1 LIMIT ?2
    )
), decision_totals AS (
    SELECT count(*) AS total, count(*) FILTER (WHERE decision = 'accept') AS accepted
    FROM (SELECT decision FROM transcript_candidate_decisions WHERE recording_id = ?1 LIMIT ?2)
)
SELECT json_object(
    'segments', s.total,
    'speaker_claim_segments', s.speaker_claims,
    'imported_segments', s.imported,
    'segments_outside_current', s.outside_current,
    'original_members', (SELECT count(*) FROM (
        SELECT 1 FROM transcript_members WHERE recording_id = ?1 AND slot = 'original' LIMIT ?2
    )),
    'current_members', (SELECT count(*) FROM (
        SELECT 1 FROM transcript_members WHERE recording_id = ?1 AND slot = 'current' LIMIT ?2
    )),
    'original_projected_segments', (SELECT count(*) FROM (
        SELECT 1 FROM transcript_member_segments WHERE recording_id = ?1 AND slot = 'original' LIMIT ?2
    )),
    'current_projected_segments', (SELECT count(*) FROM (
        SELECT 1 FROM transcript_member_segments WHERE recording_id = ?1 AND slot = 'current' LIMIT ?2
    )),
    'corrections', c.total,
    'undo_rows', c.undo_rows,
    'manual_unknown_rows', c.manual_unknown_rows,
    'profile_linked_corrections', c.profile_linked,
    'candidate_reserved', json(iif(EXISTS (SELECT 1 FROM transcript_candidates WHERE recording_id = ?1), 'true', 'false')),
    'candidate_sources', p.total,
    'candidate_attempt_slots', p.attempts,
    'candidate_decisions', d.total,
    'accepted_decisions', d.accepted,
    'ambiguous_membership', json(iif(
        EXISTS (SELECT 1 FROM transcript_state WHERE recording_id = ?1 AND (current_ambiguous OR history_ambiguous)),
        'true', 'false'))
) AS "inventory!: String"
FROM segment_totals s CROSS JOIN correction_totals c
CROSS JOIN candidate_totals p CROSS JOIN decision_totals d
