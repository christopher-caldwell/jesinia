SELECT json_array(s.id, s.recording_id, s.run_id, s.start_ms, s.ordinal) AS "header!: String",
       s.data AS "body?: String",
       coalesce((json_type(s.data) IS NOT 'object'
        OR (json_type(s.data, '$.id') IS NOT NULL AND json_extract(s.data, '$.id') IS NOT s.id)
        OR (json_type(s.data, '$.recording_id') IS NOT NULL AND json_extract(s.data, '$.recording_id') IS NOT s.recording_id)
        OR (json_type(s.data, '$.run_id') IS NOT NULL AND json_extract(s.data, '$.run_id') IS NOT s.run_id)
        OR (json_type(s.data, '$.start_ms') IS NOT NULL AND json_extract(s.data, '$.start_ms') IS NOT s.start_ms)
        OR (json_type(s.data, '$.ordinal') IS NOT NULL AND json_extract(s.data, '$.ordinal') IS NOT s.ordinal)
        OR (s.run_id <> 'import:' || s.recording_id AND NOT EXISTS (
            SELECT 1 FROM runs r WHERE r.recording_id = s.recording_id AND r.id = s.run_id))
        OR (json_extract(s.data, '$.track_id') IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM tracks t WHERE t.id = json_extract(s.data, '$.track_id') AND t.recording_id = s.recording_id))), 0) AS "invalid!: bool"
FROM segments s INDEXED BY segments_recording_id WHERE s.recording_id = ?1 ORDER BY s.id
