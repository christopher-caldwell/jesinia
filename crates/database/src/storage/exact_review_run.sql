SELECT json_array(r.id, r.recording_id, r.kind, r.status) AS "header!: String",
       r.data AS "body?: String",
       coalesce((json_type(r.data) IS NOT 'object'
        OR (json_type(r.data, '$.id') IS NOT NULL AND json_extract(r.data, '$.id') IS NOT r.id)
        OR (json_type(r.data, '$.recording_id') IS NOT NULL AND json_extract(r.data, '$.recording_id') IS NOT r.recording_id)
        OR (json_type(r.data, '$.kind') IS NOT NULL AND json_extract(r.data, '$.kind') IS NOT r.kind)
        OR (json_type(r.data, '$.status') IS NOT NULL AND json_extract(r.data, '$.status') IS NOT r.status)
        OR (json_type(r.data, '$.configuration.request.recording_id') IS NOT NULL AND json_extract(r.data, '$.configuration.request.recording_id') IS NOT r.recording_id)
        OR (json_type(r.data, '$.configuration.track.recording_id') IS NOT NULL AND json_extract(r.data, '$.configuration.track.recording_id') IS NOT r.recording_id)
        OR (json_type(r.data, '$.configuration.request.model') IS NOT NULL AND json_extract(r.data, '$.configuration.request.model') IS NOT json_extract(r.data, '$.model'))
        OR (json_type(r.data, '$.configuration.transcript_candidate.track_id') IS NOT NULL AND json_extract(r.data, '$.configuration.transcript_candidate.track_id') IS NOT coalesce(json_extract(r.data, '$.configuration.request.track_id'), json_extract(r.data, '$.configuration.track.id')))
        OR (json_type(r.data, '$.configuration.request.track_id') = 'text'
            AND NOT EXISTS (SELECT 1 FROM tracks t WHERE t.id = json_extract(r.data, '$.configuration.request.track_id') AND t.recording_id = r.recording_id))
        OR (json_extract(r.data, '$.configuration.retry_of_run_id') IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM runs predecessor
                WHERE predecessor.recording_id = r.recording_id
                  AND predecessor.id = json_extract(r.data, '$.configuration.retry_of_run_id')
                  AND predecessor.kind = r.kind AND predecessor.id <> r.id))
        OR (json_extract(r.data, '$.configuration.attribution_transcription_run_id') IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM runs attributed
                WHERE attributed.recording_id = r.recording_id AND attributed.kind = 'transcription'
                  AND attributed.id = json_extract(r.data, '$.configuration.attribution_transcription_run_id')))
        OR EXISTS (
            SELECT 1 FROM json_each(r.data, '$.configuration.publication_group.track_ids') p
            WHERE p.type <> 'text' OR NOT EXISTS (SELECT 1 FROM tracks t
                WHERE t.id = p.value AND t.recording_id = r.recording_id))
        OR (json_type(r.data, '$.configuration.track.id') IS NOT NULL
            AND json_type(r.data, '$.configuration.request.track_id') IS NOT NULL
            AND json_extract(r.data, '$.configuration.track.id') IS NOT json_extract(r.data, '$.configuration.request.track_id'))), 0) AS "invalid!: bool"
FROM runs r INDEXED BY runs_recording_id WHERE r.recording_id = ?1 ORDER BY r.id
