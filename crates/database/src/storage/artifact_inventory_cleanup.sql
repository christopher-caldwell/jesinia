WITH page AS MATERIALIZED (
    SELECT id, CASE WHEN length(CAST(data AS BLOB)) <= 524288
                         AND json_type(data, '$.files') = 'array'
                         AND json_array_length(data, '$.files') BETWEEN 1 AND 128
                    THEN data END AS bounded
    FROM cleanup_reviews
    WHERE id >= coalesce(?2, '') AND id IS NOT ?2
    ORDER BY id LIMIT ?3
), matches AS MATERIALIZED (
    SELECT p.id, json_group_array(f.key) AS ordinals
    FROM page p CROSS JOIN json_each(p.bounded, '$.files') f
    CROSS JOIN runs r ON r.id = CASE WHEN f.type = 'object' THEN json_extract(f.value, '$.run_id') END
    WHERE r.recording_id = ?1 AND f.type = 'object'
    GROUP BY p.id
)
SELECT p.id AS "id!: String", p.bounded IS NULL AS "unresolved!: bool",
       CASE WHEN m.ordinals IS NOT NULL THEN p.bounded END AS "review?: String",
       m.ordinals AS "ordinals?: String"
FROM page p LEFT JOIN matches m ON m.id = p.id
ORDER BY p.id
