SELECT
    json_extract(target.value, '$.segment_id') AS "segment_id!: String",
    EXISTS (
        SELECT 1 FROM current_transcript_segments s
        WHERE s.recording_id = ?1
          AND s.id = json_extract(target.value, '$.segment_id')
          AND s.run_id = json_extract(target.value, '$.run_id')
          AND json_extract(s.data, '$.track_id') IS json_extract(target.value, '$.track_id')
    ) AS "is_current!: bool"
FROM json_each(?2) target
