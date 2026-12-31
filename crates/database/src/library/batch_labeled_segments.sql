SELECT s.data AS "data!: String" FROM segments s
WHERE s.recording_id = ?1
  AND EXISTS (SELECT 1 FROM corrections c
              WHERE c.segment_id = s.id AND json_extract(c.data, '$.batch.id') IS NOT NULL)
ORDER BY s.start_ms, s.ordinal, s.id
