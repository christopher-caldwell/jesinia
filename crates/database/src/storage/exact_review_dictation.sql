SELECT json_array(d.id, d.recording_id) AS "header!: String",
       d.data AS "body?: String",
       coalesce((json_type(d.data) IS NOT 'object'
        OR (json_type(d.data, '$.id') IS NOT NULL AND json_extract(d.data, '$.id') IS NOT d.id)
        OR (json_type(d.data, '$.recording_id') IS NOT NULL AND json_extract(d.data, '$.recording_id') IS NOT d.recording_id)), 0) AS "invalid!: bool"
FROM dictations d INDEXED BY dictations_recording_id WHERE d.recording_id = ?1 ORDER BY d.id
