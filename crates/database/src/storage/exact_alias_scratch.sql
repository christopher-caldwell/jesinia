SELECT id, updated_at,
       CASE WHEN length(CAST(data AS BLOB)) <= 524288
                 AND (SELECT count(*) FROM json_each(data) WHERE key = 'files') = 1
                 AND json_type(data, '$.files') = 'array'
                 AND json_array_length(data, '$.files') BETWEEN 1 AND 128
            THEN data END AS "bounded?: String"
FROM cleanup_reviews WHERE id >= coalesce(?1, '') AND id IS NOT ?1
ORDER BY id LIMIT 8
