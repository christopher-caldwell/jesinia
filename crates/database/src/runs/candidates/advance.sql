UPDATE transcript_state SET revision = revision + 1
WHERE recording_id = ?1 AND revision = ?2
RETURNING revision
