SELECT
    json_extract(target.value, '$.segment_id') AS "segment_id!: String",
    EXISTS (
        SELECT 1 FROM current_transcript_segments s
        WHERE s.recording_id = ?1
          AND s.id = json_extract(target.value, '$.segment_id')
          AND s.run_id = json_extract(target.value, '$.run_id')
          AND json_extract(s.data, '$.track_id') IS json_extract(target.value, '$.track_id')
    ) AS "is_current!: bool",
    (
        SELECT COUNT(*) FROM corrections c
        WHERE c.segment_id = json_extract(target.value, '$.segment_id')
    ) AS "correction_count!: i64",
    (
        SELECT c.id FROM corrections c
        WHERE c.segment_id = json_extract(target.value, '$.segment_id')
        ORDER BY c.sequence DESC
        LIMIT 1
    ) AS "correction_id?: String",
    (
        json_extract(target.value, '$.decision_id') IS NULL
        OR EXISTS (
            SELECT 1 FROM corrections d
            WHERE d.id = json_extract(target.value, '$.decision_id')
              AND d.segment_id = json_extract(target.value, '$.segment_id')
              AND d.profile_id IS json_extract(target.value, '$.decision_profile_id')
        )
    ) AS "decision_matches!: bool"
FROM json_each(?2) target
