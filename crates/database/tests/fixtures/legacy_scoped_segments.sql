-- The current_transcript_segments selection (migration 0006), scoped to one recording.
-- The view materializes eligibility over every run in the library; a single-recording
-- read must only parse that recording's runs. Keep both selections in step.
WITH eligible AS MATERIALIZED (
 SELECT r.rowid AS position,r.id,json_extract(r.data,'$.configuration.track.id') AS track_id
 FROM runs r
 WHERE r.recording_id=?1 AND r.status='completed' AND r.kind='transcription'
 AND coalesce(json_extract(r.data,'$.configuration.request.start_ms'),0)=0
 AND json_extract(r.data,'$.configuration.request.duration_ms') IS NULL
 AND (
  json_type(r.data,'$.configuration.publication_group') IS NULL
  OR json_type(r.data,'$.configuration.publication_group')='null'
  OR (
   json_type(r.data,'$.configuration.publication_group.track_ids')='array'
   AND json_array_length(r.data,'$.configuration.publication_group.track_ids')>0
   AND NOT EXISTS (
    SELECT 1 FROM json_each(r.data,'$.configuration.publication_group.track_ids') expected
    WHERE NOT EXISTS (
     SELECT 1 FROM runs peer WHERE peer.recording_id=?1
     AND peer.kind='transcription' AND peer.status='completed'
     AND json_extract(peer.data,'$.configuration.publication_group.id')=json_extract(r.data,'$.configuration.publication_group.id')
     AND json_extract(peer.data,'$.configuration.track.id')=expected.value
     AND coalesce(json_extract(peer.data,'$.configuration.request.start_ms'),0)=0
     AND json_extract(peer.data,'$.configuration.request.duration_ms') IS NULL
    )
   )
  )
 )
), selected AS (
 SELECT e.id FROM eligible e WHERE e.position=(SELECT MAX(n.position) FROM eligible n WHERE n.track_id IS e.track_id)
)
-- Search only needs existence. Return an empty marker and stop at the first match.
SELECT CAST(CASE WHEN ?2 IS NULL THEN s.data ELSE '' END AS TEXT) AS "data!: String" FROM segments s WHERE s.recording_id=?1
 AND (s.run_id IN (SELECT id FROM selected)
 OR (s.run_id='import:'||s.recording_id AND NOT EXISTS (SELECT 1 FROM eligible)))
 AND (?2 IS NULL OR instr(lower(coalesce(
  (SELECT json_extract(c.data,'$.replacement_text') FROM corrections c
   WHERE c.segment_id=s.id ORDER BY c.sequence DESC LIMIT 1),
  json_extract(s.data,'$.text')
 )),lower(?2))>0)
ORDER BY s.start_ms IS NULL,s.start_ms,s.ordinal,s.id
LIMIT ?3
