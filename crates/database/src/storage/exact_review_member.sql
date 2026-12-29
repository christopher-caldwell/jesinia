SELECT json_array(m.recording_id, m.slot, m.kind, m.source_id) AS "header!: String",
       NULL AS "body?: String",
       coalesce((NOT EXISTS (SELECT 1 FROM transcript_state q WHERE q.recording_id = m.recording_id)
        OR (m.kind = 'run' AND NOT EXISTS (
            SELECT 1 FROM runs r WHERE r.recording_id = m.recording_id AND r.id = m.source_id
                AND r.kind = 'transcription' AND r.status = 'completed'))
        OR (m.kind = 'import' AND NOT EXISTS (
            SELECT 1 FROM segments s WHERE s.recording_id = m.recording_id AND s.id = m.source_id
                AND s.run_id = 'import:' || m.recording_id))), 0) AS "invalid!: bool"
FROM transcript_members m WHERE m.recording_id = ?1 ORDER BY m.slot, m.kind, m.source_id
