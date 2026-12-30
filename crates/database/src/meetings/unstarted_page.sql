SELECT id AS recording_id, json_extract(metadata, '$.meeting_finalization') AS "plan!: String"
FROM recordings
WHERE id >= COALESCE(?1, '') AND id IS NOT ?1
  AND json_type(metadata, '$.meeting_finalization.background_dispatch') = 'true'
  AND json_extract(metadata, '$.meeting_finalization.status') = 'pending'
  AND json_extract(metadata, '$.meeting_finalization.attempts') = 0
  AND json_extract(metadata, '$.meeting_finalization.dismissed_at') IS NULL
  AND json_type(metadata, '$.meeting_finalization.completed') = 'array'
  AND json_array_length(metadata, '$.meeting_finalization.completed') = 0
  AND json_type(metadata, '$.meeting_finalization.failures') = 'array'
  AND json_array_length(metadata, '$.meeting_finalization.failures') = 0
ORDER BY id
LIMIT ?2
