SELECT json_array(n.sequence, n.id, n.recording_id) AS "header!: String",
       n.data AS "body?: String",
       coalesce((json_type(n.data) IS NOT 'object'
        OR (json_type(n.data, '$.id') IS NOT NULL AND json_extract(n.data, '$.id') IS NOT n.id)
        OR (json_type(n.data, '$.recording_id') IS NOT NULL AND json_extract(n.data, '$.recording_id') IS NOT n.recording_id)), 0) AS "invalid!: bool"
FROM meeting_notes_revisions n INDEXED BY meeting_notes_revisions_recording WHERE n.recording_id = ?1 ORDER BY n.sequence
