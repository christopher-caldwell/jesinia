SELECT CASE WHEN length(CAST(source_key AS BLOB)) <= 128 THEN source_key END AS "source_key?: String",
       (
           source_kind = 'file'
           OR source_key GLOB 'macparakeet:*'
           OR coalesce(json_extract(metadata, '$.origin') = 'macparakeet_database_read_only', 0)
           OR (source_key NOT GLOB 'parakeet:capture:*'
               AND json_type(metadata, '$.source_folder') IS 'text')
       ) AS "external!: bool",
       CASE WHEN json_type(metadata, '$.source_id') = 'text'
           AND length(CAST(json_extract(metadata, '$.source_id') AS BLOB)) <= 128
           THEN json_extract(metadata, '$.source_id') END AS "claimed_session?: String",
       json_type(metadata, '$.source_id') IS NOT NULL
           AND json_type(metadata, '$.source_id') IS NOT 'null' AS "has_claim!: bool",
       CASE WHEN json_type(metadata, '$.source_folder') = 'text'
           AND length(CAST(json_extract(metadata, '$.source_folder') AS BLOB)) <= 4096
           THEN json_extract(metadata, '$.source_folder') END AS "saved_folder?: String",
       json_type(metadata, '$.source_folder') IS NOT NULL
           AND json_type(metadata, '$.source_folder') IS NOT 'null' AS "has_folder!: bool"
FROM recordings
WHERE id = ?1
