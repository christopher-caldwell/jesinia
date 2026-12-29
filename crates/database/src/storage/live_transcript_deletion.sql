SELECT i.operation_id AS "operation_id!: String", i.review_id AS "review_id!: String", i.review_revision AS "review_revision!: i64",
       i.state AS "state!: String", t.started_at_ms AS "started_at_ms?: i64"
FROM content_removal_intents i
JOIN content_removal_reviews r ON r.id = i.review_id
LEFT JOIN transcript_deletions t ON t.operation_id = i.operation_id
WHERE i.recording_id = ?1 AND r.scope = ?2 AND i.state IN ('pending', 'prepared')
