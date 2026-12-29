SELECT json_extract(r.data, '$.configuration.transcript_initialization.revision') AS "revision!: i64",
       s.revision AS "current_revision!: i64",
       json_extract(r.data, '$.configuration.meeting_finalization_id') AS "finalization_id: String"
FROM transcript_state s
JOIN transcript_members current ON current.recording_id = s.recording_id
    AND current.slot = 'current' AND current.kind = 'run'
JOIN runs r ON r.recording_id = s.recording_id AND r.id = current.source_id
WHERE s.recording_id = ?1
  AND json_extract(r.data, '$.configuration.transcript_candidate.candidate_id') = ?2
  AND json_type(r.data, '$.configuration.transcript_initialization.revision') = 'integer'
  AND s.current_ambiguous = 0
  AND NOT EXISTS (
      SELECT 1 FROM json_each(r.data, '$.configuration.transcript_initialization.run_ids') expected
      CROSS JOIN (SELECT 'original' AS slot UNION ALL SELECT 'current') slots
      WHERE NOT EXISTS (
          SELECT 1 FROM transcript_members m
          JOIN runs peer ON peer.recording_id = m.recording_id AND peer.id = m.source_id
          WHERE m.recording_id = s.recording_id AND m.slot = slots.slot AND m.kind = 'run'
            AND m.source_id = expected.value
            AND peer.status = 'completed' AND peer.kind = 'transcription'
            AND json_extract(peer.data, '$.configuration.transcript_candidate.candidate_id') = ?2
            AND json_extract(peer.data, '$.configuration.meeting_finalization_id')
                IS json_extract(r.data, '$.configuration.meeting_finalization_id')
            AND json_extract(peer.data, '$.configuration.meeting_analysis_id')
                IS json_extract(r.data, '$.configuration.meeting_analysis_id')
      )
  )
  AND (SELECT count(*) FROM transcript_members m WHERE m.recording_id = s.recording_id) =
      2 * json_array_length(r.data, '$.configuration.transcript_initialization.run_ids')
LIMIT 1
