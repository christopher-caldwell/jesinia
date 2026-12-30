-- No recording column exists here. Use indexed review order and resolve each
-- bounded legacy file list against run primary keys, then emit one row at a time.
SELECT c.id, c.data, c.updated_at,
       coalesce(json_extract(stat.value, '$.bound_count'), 0) AS "bound_count!: i64",
       coalesce(json_extract(stat.value, '$.foreign_count'), 0) AS "foreign_count!: i64",
       coalesce(json_extract(stat.value, '$.unknown_count'), 0) AS "unknown_count!: i64",
       json_extract(stat.value, '$.bound_count') IS NULL AS "opaque!: bool"
FROM cleanup_reviews c
LEFT JOIN json_each(
    CASE
        WHEN length(CAST(c.data AS BLOB)) <= 524288
             AND (SELECT count(*) FROM json_each(c.data) a WHERE a.key = 'files') = 1
             AND json_type(c.data, '$.files') = 'array'
             AND json_array_length(c.data, '$.files') BETWEEN 1 AND 128
        THEN json_array((
            SELECT json_object(
                'bound_count', count(*) FILTER (WHERE r.recording_id = ?1),
                'foreign_count', count(*) FILTER (WHERE r.recording_id <> ?1),
                'unknown_count', count(*) FILTER (WHERE r.id IS NULL))
            FROM json_each(c.data, '$.files') f
            LEFT JOIN runs r ON r.id = CASE WHEN f.type = 'object' THEN json_extract(f.value, '$.run_id') END
        ))
    END
) stat ON true
-- The JSON aggregate above returns one small header; its body stays untouched
-- until matching or ambiguous evidence actually enters the stamped scope.
WHERE coalesce(json_extract(stat.value,'$.bound_count') > 0 OR json_extract(stat.value,'$.unknown_count') > 0, 1)
ORDER BY c.id
