SELECT i.operation_id, i.review_id, i.recording_id, i.review_revision, i.authorized_at_ms, i.withdrawn_at_ms,
       i.prepared_at_ms, i.aborted_at_ms,
       r.scope, r.library
FROM content_removal_intents i JOIN content_removal_reviews r ON r.id = i.review_id
WHERE i.state = 'prepared' AND i.operation_id > ?1 AND r.library = ?2
ORDER BY i.operation_id LIMIT ?3
