SELECT json_array(c.sequence, c.id, c.segment_id, c.profile_id) AS "header!: String",
       c.data AS "body?: String",
       coalesce((json_type(c.data) IS NOT 'object'
        OR (json_type(c.data, '$.id') IS NOT NULL AND json_extract(c.data, '$.id') IS NOT c.id)
        OR (json_type(c.data, '$.segment_id') IS NOT NULL AND json_extract(c.data, '$.segment_id') IS NOT c.segment_id)
        OR (json_type(c.data, '$.profile_id') IS NOT NULL AND json_extract(c.data, '$.profile_id') IS NOT c.profile_id)
        OR (c.profile_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM speaker_profiles p WHERE p.id = c.profile_id))), 0) AS "invalid!: bool"
FROM segments s INDEXED BY segments_recording_id
CROSS JOIN corrections c INDEXED BY corrections_segment ON c.segment_id = s.id
WHERE s.recording_id = ?1 ORDER BY s.id, c.sequence
