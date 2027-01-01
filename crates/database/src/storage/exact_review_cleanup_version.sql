SELECT json_array(v.sequence, v.id, v.recording_id) AS "header!: String",
       v.data AS "body?: String",
       coalesce((json_type(v.data) IS NOT 'object'
        OR (json_type(v.data, '$.id') IS NOT NULL AND json_extract(v.data, '$.id') IS NOT v.id)
        OR (json_type(v.data, '$.recording_id') IS NOT NULL AND json_extract(v.data, '$.recording_id') IS NOT v.recording_id)), 0) AS "invalid!: bool"
FROM transcript_cleanup_versions v INDEXED BY transcript_cleanup_versions_recording WHERE v.recording_id = ?1 ORDER BY v.sequence
