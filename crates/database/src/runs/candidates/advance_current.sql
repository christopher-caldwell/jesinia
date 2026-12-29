UPDATE transcript_state SET revision = revision + 1, current_ambiguous = 0
WHERE recording_id = ?1 AND revision = ?2
RETURNING revision
