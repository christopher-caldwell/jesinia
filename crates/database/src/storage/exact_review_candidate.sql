SELECT json_array(c.recording_id, c.id, c.base_revision, c.model, c.model_revision, c.whole_recording) AS "header!: String",
       NULL AS "body?: String",
       coalesce((NOT EXISTS (SELECT 1 FROM transcript_state t WHERE t.recording_id = c.recording_id AND t.revision >= c.base_revision)
        OR NOT EXISTS (SELECT 1 FROM transcript_candidate_sources s WHERE s.candidate_id = c.id)), 0) AS "invalid!: bool"
FROM transcript_candidates c WHERE c.recording_id = ?1
