SELECT json_array(s.id, s.recording_id) AS "header!: String",
       s.data AS "body?: String",
       coalesce((json_type(s.data) IS NOT 'object'
        OR (json_type(s.data, '$.id') IS NOT NULL AND json_extract(s.data, '$.id') IS NOT s.id)
        OR (json_type(s.data, '$.recording_id') IS NOT NULL AND json_extract(s.data, '$.recording_id') IS NOT s.recording_id)
        OR (json_extract(s.data, '$.track_id') IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM tracks t WHERE t.id = json_extract(s.data, '$.track_id') AND t.recording_id = s.recording_id))), 0) AS "invalid!: bool"
FROM speaker_suggestions s INDEXED BY suggestions_recording WHERE s.recording_id = ?1 ORDER BY s.rowid
