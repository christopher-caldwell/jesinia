WITH resolution_totals AS (
    SELECT count(*) AS total, count(profile_id) AS profile_linked
    FROM (
        SELECT r.profile_id
        FROM (SELECT id FROM speaker_suggestions WHERE recording_id = ?1 LIMIT ?2) s
        CROSS JOIN suggestion_resolutions r WHERE r.suggestion_id = s.id LIMIT ?2
    )
), revision_totals AS (
    SELECT count(*) AS total,
        count(*) FILTER (WHERE has_template) AS with_template
    FROM (
        SELECT json_type(data, '$.template') <> 'null' AS has_template
        FROM meeting_notes_revisions WHERE recording_id = ?1 ORDER BY sequence LIMIT ?2
    )
), receipt_totals AS (
    SELECT count(*) AS total,
        count(*) FILTER (WHERE has_raw) AS raw,
        count(*) FILTER (WHERE has_enhanced) AS enhanced
    FROM (
        SELECT json_type(data, '$.raw') = 'text' AS has_raw,
            json_type(data, '$.enhanced') = 'text' AS has_enhanced
        FROM dictations WHERE recording_id = ?1 LIMIT ?2
    )
), cleanup_totals AS (
    SELECT count(*) AS total
    FROM (
        SELECT 1 FROM transcript_cleanup_versions
        WHERE recording_id = ?1 ORDER BY sequence LIMIT ?2
    )
)
SELECT json_object(
    'speaker_suggestions', (SELECT count(*) FROM (
        SELECT 1 FROM speaker_suggestions WHERE recording_id = ?1 LIMIT ?2
    )),
    'suggestion_resolutions', r.total,
    'profile_linked_resolutions', r.profile_linked,
    'note_revisions', n.total,
    'notes_template_reference', json(iif(n.with_template > 0, 'true', 'false')),
    'assistance_claims', (SELECT count(*) FROM (
        SELECT 1 FROM meeting_assistance_automatic WHERE recording_id = ?1 LIMIT ?2
    )),
    'unfinished_assistance', json(iif(EXISTS (
        SELECT 1 FROM meeting_assistance_automatic WHERE recording_id = ?1 AND outcome IS NULL
    ), 'true', 'false')),
    'dictation_receipts', d.total,
    'dictation_raw_copies', d.raw,
    'dictation_enhanced_copies', d.enhanced,
    'cleanup_versions', c.total
) AS "inventory!: String"
FROM resolution_totals r CROSS JOIN revision_totals n CROSS JOIN receipt_totals d
CROSS JOIN cleanup_totals c
