SELECT s.id, s.run_id, c.data, c.profile_id,
    (EXISTS (SELECT 1 FROM transcript_members m
             WHERE m.recording_id = s.recording_id AND m.slot = 'current'
               AND m.kind = 'import' AND m.source_id = s.id)
     OR EXISTS (SELECT 1 FROM transcript_members m
                WHERE m.recording_id = s.recording_id AND m.slot = 'current'
                  AND m.kind = 'run' AND m.source_id = s.run_id)) AS "in_current!: bool",
    (EXISTS (SELECT 1 FROM transcript_members m
             WHERE m.recording_id = s.recording_id AND m.slot = 'original'
               AND m.kind = 'import' AND m.source_id = s.id)
     OR EXISTS (SELECT 1 FROM transcript_members m
                WHERE m.recording_id = s.recording_id AND m.slot = 'original'
                  AND m.kind = 'run' AND m.source_id = s.run_id)) AS "in_original!: bool"
FROM segments s
JOIN corrections c ON c.segment_id = s.id
WHERE s.recording_id = ?1
ORDER BY s.id, c.sequence
