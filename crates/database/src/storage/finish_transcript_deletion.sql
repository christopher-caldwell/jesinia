UPDATE transcript_deletions SET completed_at_ms = ?2
WHERE operation_id = ?1 AND completed_at_ms IS NULL
