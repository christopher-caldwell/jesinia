SELECT s.revision, r.metadata,
       (s.current_ambiguous = 0 AND s.history_ambiguous = 0
        AND s.correction_sequence = 0
        AND NOT EXISTS (SELECT 1 FROM transcript_members m WHERE m.recording_id = s.recording_id)
        AND NOT EXISTS (
            SELECT 1 FROM segments i
            WHERE i.recording_id = s.recording_id AND i.run_id = 'import:' || s.recording_id
        )
        AND coalesce(json_type(r.original, '$.transcript'), 'null') = 'null'
        AND (r.source_key NOT LIKE 'macparakeet:%'
             OR (r.source_key LIKE 'macparakeet:meeting:%'
                 AND json_type(r.original, '$.transcript') IS 'null'
                 AND json_extract(r.metadata, '$.origin') IS NOT 'macparakeet_database_read_only'))
       ) AS "can_initialize!: bool"
FROM transcript_state s JOIN recordings r ON r.id = s.recording_id
WHERE s.recording_id = ?1
