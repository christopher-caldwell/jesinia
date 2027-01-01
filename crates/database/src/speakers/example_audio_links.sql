-- Lightweight eligibility evidence for one recording. Never selects the vector
-- payload. A valid track identifies its recording even when declared metadata
-- is missing or inconsistent; contributor links count only when their segment
-- is active in this recording.
SELECT example.id AS "id!: String",
       example.profile_id AS "profile_id!: String",
       json_extract(example.data, '$.track_id') AS "track_id?: String",
       json_extract(example.data, '$.start_ms') AS "start_ms?: i64",
       json_extract(example.data, '$.end_ms') AS "end_ms?: i64",
       EXISTS (
           SELECT 1 FROM tracks track
           WHERE track.id = json_extract(example.data, '$.track_id')
             AND track.recording_id = ?1
       ) AS "track_in_recording!: bool",
       source.segment_id AS "contributor?: String"
FROM voice_examples example
LEFT JOIN (
    SELECT link.example_id, link.segment_id
    FROM voice_example_sources link
    JOIN segments segment
      ON segment.id = link.segment_id
     AND segment.recording_id = ?1
) source ON source.example_id = example.id
WHERE EXISTS (
    SELECT 1 FROM tracks track
    WHERE track.id = json_extract(example.data, '$.track_id')
      AND track.recording_id = ?1
)
OR (
    json_extract(example.data, '$.recording_id') = ?1
    AND NOT EXISTS (
        SELECT 1 FROM tracks other
        WHERE other.id = json_extract(example.data, '$.track_id')
          AND other.recording_id <> ?1
    )
)
ORDER BY example.id, source.segment_id
