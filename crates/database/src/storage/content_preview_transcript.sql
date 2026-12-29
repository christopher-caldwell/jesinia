WITH scoped AS (
    SELECT CASE WHEN json_type(data, '$.text') = 'text'
                THEN length(CAST(json_extract(data, '$.text') AS BLOB))
           END AS bytes
    FROM current_transcript_segments
    WHERE recording_id = ?1
    LIMIT ?2
)
SELECT count(*) AS "observed_segments!: i64",
       count(bytes) AS "text_segments!: i64",
       COALESCE(sum(bytes), 0) AS "logical_bytes!: i64"
FROM scoped
