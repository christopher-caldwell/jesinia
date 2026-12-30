SELECT json_array(s.recording_id, s.candidate_id, s.track_id, s.run_id, s.usable_full_source) AS "header!: String",
       NULL AS "body?: String",
       coalesce((s.recording_id IS NOT c.recording_id
        OR NOT EXISTS (SELECT 1 FROM tracks t WHERE t.id = s.track_id AND t.recording_id = c.recording_id)
        OR (s.run_id IS NULL AND s.usable_full_source = 1)
        OR (s.run_id IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM runs r WHERE r.recording_id = c.recording_id AND r.id = s.run_id
                AND r.kind = 'transcription'
                AND (s.usable_full_source = 0 OR r.status = 'completed')
                AND json_extract(r.data, '$.configuration.transcript_candidate.candidate_id') = c.id
                AND json_extract(r.data, '$.configuration.transcript_candidate.track_id') = s.track_id))), 0) AS "invalid!: bool"
FROM transcript_candidates c CROSS JOIN transcript_candidate_sources s ON s.candidate_id = c.id
WHERE c.recording_id = ?1 ORDER BY s.track_id
