SELECT json_array(v.id, v.profile_id) AS "header!: String",
       v.data AS "body?: String",
       coalesce((json_type(v.data) IS NOT 'object'
        OR (json_type(v.data, '$.id') IS NOT NULL AND json_extract(v.data, '$.id') IS NOT v.id)
        OR (json_type(v.data, '$.profile_id') IS NOT NULL AND json_extract(v.data, '$.profile_id') IS NOT v.profile_id)
        OR (json_extract(v.data, '$.recording_id') IS NOT ?1)
        OR NOT EXISTS (SELECT 1 FROM tracks t WHERE t.id = json_extract(v.data, '$.track_id') AND t.recording_id = ?1)
        OR NOT EXISTS (SELECT 1 FROM speaker_profiles p WHERE p.id = v.profile_id)), 0) AS "invalid!: bool"
FROM tracks t INDEXED BY tracks_recording CROSS JOIN voice_examples v INDEXED BY voice_examples_track_ref
ON json_extract(v.data, '$.track_id') = +t.id
WHERE t.recording_id = ?1 AND json_extract(v.data, '$.recording_id') IS NOT ?1
ORDER BY t.rowid, v.rowid
