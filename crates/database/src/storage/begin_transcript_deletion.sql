INSERT INTO transcript_deletions(operation_id, review_id, recording_id, scope, review_revision, started_at_ms, library_identity)
SELECT i.operation_id, i.review_id, i.recording_id, r.scope, i.review_revision, ?2, ?3
FROM content_removal_intents i JOIN content_removal_reviews r ON r.id = i.review_id
JOIN recordings source ON source.id = i.recording_id
WHERE i.operation_id = ?1 AND i.state = 'prepared'
    AND source.source_key GLOB 'parakeet:capture:*' AND i.prepared_at_ms <= ?2
