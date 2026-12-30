SELECT id, CASE WHEN json_type(metadata, '$.source_folder') = 'text'
                 AND length(CAST(json_extract(metadata, '$.source_folder') AS BLOB)) <= 4096
                 AND (SELECT count(*) FROM json_each(metadata) WHERE key = 'source_folder') = 1
                THEN json_extract(metadata, '$.source_folder') END AS "path?: String",
       (json_type(metadata, '$.source_folder') IS NULL OR json_type(metadata, '$.source_folder') IS 'null')
           AND NOT EXISTS (SELECT 1 FROM json_each(metadata)
                          WHERE key = 'source_folder' AND type IS NOT 'null') AS "unclaimed!: bool"
FROM recordings WHERE id >= coalesce(?1, '') AND id IS NOT ?1
ORDER BY id LIMIT 256
