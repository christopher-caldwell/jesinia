SELECT json_array(r.sequence, r.id, r.suggestion_id, r.profile_id) AS "header!: String",
       r.data AS "body?: String",
       coalesce((json_type(r.data) IS NOT 'object'
        OR (json_type(r.data, '$.id') IS NOT NULL AND json_extract(r.data, '$.id') IS NOT r.id)
        OR (json_type(r.data, '$.suggestion_id') IS NOT NULL AND json_extract(r.data, '$.suggestion_id') IS NOT r.suggestion_id)
        OR (json_type(r.data, '$.profile_id') IS NOT NULL AND json_extract(r.data, '$.profile_id') IS NOT r.profile_id)
        OR (json_extract(r.data, '$.segment_id') IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM segments g WHERE g.id = json_extract(r.data, '$.segment_id') AND g.recording_id = s.recording_id))
        OR (json_extract(r.data, '$.correction_id') IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM corrections c JOIN segments g ON g.id = c.segment_id
                WHERE c.id = json_extract(r.data, '$.correction_id') AND g.recording_id = s.recording_id
                  AND (json_extract(r.data, '$.segment_id') IS NULL OR g.id = json_extract(r.data, '$.segment_id'))))
        OR (r.profile_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM speaker_profiles p WHERE p.id = r.profile_id))), 0) AS "invalid!: bool"
FROM speaker_suggestions s INDEXED BY suggestions_recording
CROSS JOIN suggestion_resolutions r INDEXED BY resolutions_suggestion ON r.suggestion_id = s.id
WHERE s.recording_id = ?1 ORDER BY s.rowid, r.sequence
