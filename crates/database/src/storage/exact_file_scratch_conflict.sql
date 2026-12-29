-- Stream claim owners for the exact names in one bounded ledger page.
SELECT c.id AS "review_id!: String",
       CASE WHEN f.type IS 'object'
            THEN json_extract(f.value, '$.relative_path') END AS "path!: String"
FROM cleanup_reviews c
CROSS JOIN json_each(
    CASE WHEN length(CAST(c.data AS BLOB)) <= 524288
          AND json_type(c.data, '$.files') = 'array'
          AND json_array_length(c.data, '$.files') BETWEEN 1 AND 128
         THEN c.data END,
    '$.files'
) f
WHERE (CASE WHEN f.type IS 'object' THEN json_extract(f.value, '$.relative_path') END)
      IN (SELECT value FROM json_each(?1))
