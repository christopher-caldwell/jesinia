-- Lightweight eligibility evidence for one recording. Never selects the vector
-- payload. Matching example ids use both existing expression indexes; a valid
-- track keeps its recording even when declared metadata is missing or
-- inconsistent. Contributor links count only when their segment is active in
-- this recording.
WITH matching AS (
    SELECT voice_examples.id AS id
    FROM tracks
    CROSS JOIN voice_examples
    WHERE tracks.recording_id = ?1
      AND json_extract(voice_examples.data, '$.track_id') = +tracks.id
    UNION
    SELECT voice_examples.id AS id
    FROM voice_examples
    LEFT JOIN tracks declared_track
      ON declared_track.id = json_extract(voice_examples.data, '$.track_id')
    WHERE json_extract(voice_examples.data, '$.recording_id') = ?1
      AND (declared_track.recording_id IS NULL OR declared_track.recording_id = ?1)
)
SELECT voice_examples.id AS "id!: String",
       voice_examples.profile_id AS "profile_id!: String",
       json_extract(voice_examples.data, '$.track_id') AS "track_id?: String",
       json_extract(voice_examples.data, '$.start_ms') AS "start_ms?: i64",
       json_extract(voice_examples.data, '$.end_ms') AS "end_ms?: i64",
       CASE WHEN example_track.recording_id = ?1 THEN 1 ELSE 0 END AS "track_in_recording!: bool",
       CASE
           WHEN source.segment_id IS NOT NULL AND segment.recording_id = ?1
           THEN source.segment_id
       END AS "contributor?: String"
FROM matching
JOIN voice_examples ON voice_examples.id = matching.id
LEFT JOIN tracks example_track
  ON example_track.id = json_extract(voice_examples.data, '$.track_id')
LEFT JOIN voice_example_sources source
  ON source.example_id = voice_examples.id
LEFT JOIN segments segment
  ON segment.id = source.segment_id
ORDER BY voice_examples.id, source.segment_id
