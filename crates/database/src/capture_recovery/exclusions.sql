WITH RECURSIVE ids(position, recording_id) AS (
    SELECT 0, json_extract(?1, '$[0]') WHERE json_array_length(?1) > 0
    UNION ALL
    SELECT position + 1, json_extract(?1, '$[' || (position + 1) || ']')
    FROM ids
    WHERE position + 1 < json_array_length(?1)
)
SELECT
    ids.position AS "position!: i64",
    CASE
        WHEN exclusions.state = 'removed' THEN 'removed'
        WHEN recordings.id IS NOT NULL THEN 'imported'
        ELSE exclusions.state
    END AS "state!: String"
FROM ids
LEFT JOIN capture_recovery_exclusions AS exclusions ON exclusions.recording_id = ids.recording_id
LEFT JOIN recordings ON recordings.id = ids.recording_id
WHERE exclusions.recording_id IS NOT NULL OR recordings.id IS NOT NULL
