SELECT id,
       status = 'running' AS "active!: bool",
       coalesce(json_type(data, '$.configuration') <> 'null', 0) AS "has_config!: bool",
       coalesce(json_type(data, '$.configuration.request') = 'object', 0) AS "has_request!: bool",
       coalesce(
           json_extract(data, '$.id') = id
           AND json_extract(data, '$.recording_id') = recording_id
           AND json_extract(data, '$.configuration.request.recording_id') = recording_id
           AND json_type(data, '$.model') = 'text'
           AND json_extract(data, '$.model') = json_extract(data, '$.configuration.request.model')
           AND json_type(data, '$.configuration.request.track_id') = 'text'
           AND json_extract(data, '$.configuration.request.track_id') <> ''
           AND json_extract(data, '$.configuration.request.track_id') = json_extract(data, '$.configuration.track.id')
           AND json_extract(data, '$.configuration.track.recording_id') = recording_id
           AND json_type(data, '$.configuration.request.start_ms') = 'integer'
           AND json_extract(data, '$.configuration.request.start_ms') >= 0,
           0
       ) AS "bound!: bool",
       CASE WHEN json_type(data, '$.model') = 'text'
                  AND length(CAST(json_extract(data, '$.model') AS BLOB)) <= 128
            THEN json_extract(data, '$.model') END AS "model?: String",
       CASE WHEN json_type(data, '$.configuration.request.track_id') = 'text'
                  AND length(CAST(json_extract(data, '$.configuration.request.track_id') AS BLOB)) <= 256
            THEN json_extract(data, '$.configuration.request.track_id') END AS "track_id?: String",
       coalesce(json_type(data, '$.result') <> 'null', 0) AS "has_result!: bool",
       coalesce(json_type(data, '$.result.raw') <> 'null', 0) AS "has_raw!: bool"
FROM runs
WHERE recording_id = ?1 AND id >= coalesce(?2, '') AND id IS NOT ?2
ORDER BY id LIMIT ?3
