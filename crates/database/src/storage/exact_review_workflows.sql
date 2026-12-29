WITH recording AS NOT MATERIALIZED (
    SELECT id, metadata FROM recordings WHERE id = ?1
), analysis_entries AS NOT MATERIALIZED (
    SELECT json_extract(metadata, '$.meeting_analysis') AS body
    FROM recording WHERE json_type(metadata, '$.meeting_analysis') IS 'object'
    UNION ALL
    SELECT CASE WHEN h.type = 'object' THEN h.value ELSE '{}' END
    FROM recording CROSS JOIN json_each(metadata, '$.analysis_history') h
    WHERE json_type(metadata, '$.analysis_history') IS 'array'
)
SELECT json_array(r.id) AS "header!: String", NULL AS "body?: String",
       (
           (json_type(r.metadata, '$.meeting_finalization') IS NOT NULL
               AND json_type(r.metadata, '$.meeting_finalization') IS NOT 'null'
               AND (
                   json_type(r.metadata, '$.meeting_finalization') IS NOT 'object'
                   OR json_extract(r.metadata, '$.meeting_finalization.recording_id') IS NOT r.id
                   OR json_type(r.metadata, '$.meeting_finalization.track_ids') IS NOT 'array'
                   OR json_type(r.metadata, '$.meeting_finalization.completed') IS NOT 'array'
                   OR EXISTS (
                       SELECT 1 FROM json_each(r.metadata, '$.meeting_finalization.track_ids') p
                       WHERE p.type <> 'text' OR NOT EXISTS (
                           SELECT 1 FROM tracks t WHERE t.id = p.value AND t.recording_id = r.id))
                   OR EXISTS (
                       SELECT 1 FROM json_each(r.metadata, '$.meeting_finalization.completed') c
                       WHERE CASE WHEN c.type = 'object' THEN
                           NOT EXISTS (SELECT 1 FROM tracks t
                               WHERE t.id = json_extract(c.value, '$.track_id') AND t.recording_id = r.id)
                           OR NOT EXISTS (SELECT 1 FROM runs w
                               WHERE w.recording_id = r.id AND w.id = json_extract(c.value, '$.run_id')
                                 AND w.kind = 'transcription' AND w.status = 'completed')
                           ELSE 1 END)
               ))
           OR (json_type(r.metadata, '$.meeting_analysis') IS NOT NULL
               AND json_type(r.metadata, '$.meeting_analysis') NOT IN ('object', 'null'))
           OR (json_type(r.metadata, '$.analysis_history') IS NOT NULL
               AND json_type(r.metadata, '$.analysis_history') NOT IN ('array', 'null'))
           OR EXISTS (
               SELECT 1 FROM analysis_entries a
               WHERE json_extract(a.body, '$.recording_id') IS NOT r.id
                  OR json_type(a.body, '$.sources') IS NOT 'array'
                  OR EXISTS (
                      SELECT 1 FROM json_each(a.body, '$.sources') s
                      WHERE CASE WHEN s.type = 'object' THEN
                          json_extract(s.value, '$.track.recording_id') IS NOT r.id
                          OR NOT EXISTS (SELECT 1 FROM tracks t
                              WHERE t.id = json_extract(s.value, '$.track.id') AND t.recording_id = r.id)
                          OR (json_extract(s.value, '$.transcription') IS NOT NULL AND NOT EXISTS (
                              SELECT 1 FROM runs w WHERE w.recording_id = r.id
                                AND w.id = json_extract(s.value, '$.transcription') AND w.kind = 'transcription'))
                          OR (json_extract(s.value, '$.diarization') IS NOT NULL AND NOT EXISTS (
                              SELECT 1 FROM runs w WHERE w.recording_id = r.id
                                AND w.id = json_extract(s.value, '$.diarization') AND w.kind = 'diarization'))
                          ELSE 1 END))
       ) AS "invalid!: bool"
FROM recording r
