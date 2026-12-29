WITH plan AS (
    SELECT id, json_extract(metadata, '$.meeting_finalization') AS data
    FROM recordings
    WHERE id = ?1 AND source_kind = 'meeting'
      AND json_extract(metadata, '$.meeting_finalization.id') = ?2
      AND json_extract(metadata, '$.meeting_finalization.status') = 'completed'
)
SELECT EXISTS (
    SELECT 1 FROM plan
    WHERE json_array_length(plan.data, '$.track_ids') > 0
      AND json_array_length(plan.data, '$.track_ids') = json_array_length(plan.data, '$.completed')
      AND json_array_length(plan.data, '$.track_ids') = (
          SELECT count(*) FROM transcript_members m WHERE m.recording_id = plan.id AND m.slot = 'current'
      )
      AND NOT EXISTS (
          SELECT 1 FROM json_each(plan.data, '$.track_ids') source
          WHERE NOT EXISTS (
              SELECT 1 FROM json_each(plan.data, '$.completed') checkpoint
              JOIN transcript_members m ON m.recording_id = plan.id
                  AND m.slot = 'current' AND m.kind = 'run'
                  AND m.source_id = json_extract(checkpoint.value, '$.run_id')
              JOIN runs r ON r.recording_id = m.recording_id AND r.id = m.source_id
              JOIN tracks t ON t.recording_id = m.recording_id AND t.id = source.value
              WHERE json_extract(checkpoint.value, '$.track_id') = source.value
                AND json_extract(r.data, '$.configuration.transcript_candidate.track_id') = source.value
                AND json_extract(t.data, '$.available') = 1
                AND json_extract(t.data, '$.kind') IS NOT 'playback'
          )
      )
) AS "eligible!: bool"
