-- Historical source snapshots can outlive their original track locators.
-- Scoped runs are already covered by the exact recording stamp.
SELECT id,
       CASE WHEN json_type(data, '$.configuration.track.path') = 'text'
                 AND length(CAST(json_extract(data, '$.configuration.track.path') AS BLOB)) <= 4096
                 AND json_extract(data, '$.configuration.track.recording_id') IS recording_id
                 AND (SELECT count(*) FROM json_each(data) WHERE key = 'configuration') = 1
                 AND (SELECT count(*) FROM json_each(data, '$.configuration') WHERE key = 'track') = 1
                 AND (SELECT count(*) FROM json_each(data, '$.configuration.track') WHERE key = 'path') = 1
            THEN json_extract(data, '$.configuration.track.path') END AS "path?: String",
       (recording_id = ?2 OR (
            coalesce(json_type(data, '$.configuration'), 'null') IN ('object', 'null')
            AND coalesce(json_type(data, '$.configuration.track'), 'null') IN ('object', 'null')
            AND json_type(data, '$.configuration.track.path') IS NULL
            AND (SELECT count(*) FROM json_each(data) WHERE key = 'configuration') <= 1
            AND (SELECT count(*) FROM json_each(data, '$.configuration') WHERE key = 'track') <= 1
       ))
            AS "unclaimed!: bool"
FROM runs
WHERE id >= coalesce(?1, '') AND id IS NOT ?1
ORDER BY id LIMIT 256
