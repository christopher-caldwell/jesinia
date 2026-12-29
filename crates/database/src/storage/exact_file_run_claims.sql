-- Stream matching rows in one legacy traversal per bounded run page.
-- The reader caps distinct names independently for each run.
SELECT CASE WHEN f.type IS 'object'
            THEN json_extract(f.value, '$.run_id') END AS "run_id!: String",
       CASE WHEN f.type IS 'object'
       AND length(CAST(json_extract(f.value, '$.relative_path') AS BLOB)) <= 256
       THEN json_extract(f.value, '$.relative_path') END AS "path?: String"
FROM cleanup_reviews c
CROSS JOIN json_each(
    CASE WHEN length(CAST(c.data AS BLOB)) <= 524288
          AND json_type(c.data, '$.files') = 'array'
          AND json_array_length(c.data, '$.files') BETWEEN 1 AND 128
         THEN c.data END,
    '$.files'
) f
WHERE (CASE WHEN f.type IS 'object' THEN json_extract(f.value, '$.run_id') END)
      IN (SELECT value FROM json_each(?1))
