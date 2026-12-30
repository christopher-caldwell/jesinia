SELECT json_array(d.recording_id, d.candidate_id, d.decision, d.expected_revision, d.resulting_revision, d.finalization_id, d.analysis_id) AS "header!: String",
       d.run_ids AS "body?: String",
       coalesce((NOT EXISTS (SELECT 1 FROM transcript_state t WHERE t.recording_id = d.recording_id AND t.revision >= d.resulting_revision)
        OR (d.decision = 'accept' AND json_array_length(d.run_ids) = 0)
        OR json_array_length(d.run_ids) > 128
        OR (CASE WHEN json_array_length(d.run_ids) <= 128 THEN
          (SELECT count(DISTINCT value) <> count(*) FROM json_each(d.run_ids))
          OR EXISTS (
            SELECT 1 FROM json_each(d.run_ids) j
            WHERE j.type IS NOT 'text' OR NOT EXISTS (
                SELECT 1 FROM runs r WHERE r.recording_id = d.recording_id AND r.id = j.value
                    AND r.kind = 'transcription' AND (d.decision = 'discard' OR r.status = 'completed')
                    AND json_extract(r.data, '$.configuration.transcript_candidate.candidate_id') = d.candidate_id
                    AND (d.finalization_id IS NULL OR json_extract(r.data, '$.configuration.meeting_finalization_id') = d.finalization_id)
                    AND (d.analysis_id IS NULL OR json_extract(r.data, '$.configuration.meeting_analysis_id') = d.analysis_id)
            )
          ) ELSE 0 END)), 0) AS "invalid!: bool"
FROM transcript_candidate_decisions d WHERE d.recording_id = ?1 ORDER BY d.candidate_id
