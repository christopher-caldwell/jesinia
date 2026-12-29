SELECT operation_id, review_id, recording_id, scope, review_revision, library_identity, started_at_ms, completed_at_ms
FROM transcript_deletions WHERE operation_id = ?1
