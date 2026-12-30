SELECT CASE WHEN length(CAST(original AS BLOB)) <= 65536
                 AND json_type(original) = 'object' THEN original END AS "metadata?: String"
FROM recordings WHERE id = ?1 AND source_kind = 'youtube'
