SELECT data FROM tracks WHERE recording_id = ?1
  AND json_extract(data, '$.kind') IS NOT 'playback'
ORDER BY id
