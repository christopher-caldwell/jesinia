SELECT id,
       CASE WHEN json_type(data, '$.configuration.ownership_protocol') = 'text'
            THEN json_extract(data, '$.configuration.ownership_protocol')
       END AS "protocol?: String",
       json_extract(data, '$.configuration.ownership_protocol') IS NOT NULL AS "marked!: bool"
FROM runs
WHERE recording_id = ?1
ORDER BY id
LIMIT ?2
