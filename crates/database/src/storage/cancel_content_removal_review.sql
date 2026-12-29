UPDATE content_removal_reviews
SET revision = revision + 1, cancelled_at_ms = ?3
WHERE id = ?1 AND revision = ?2 AND cancelled_at_ms IS NULL
    AND created_at_ms <= ?3
    AND NOT EXISTS (
        SELECT 1 FROM content_removal_intents i WHERE i.review_id = content_removal_reviews.id
            AND i.state IN ('pending', 'prepared')
    )
    AND EXISTS (SELECT 1 FROM content_removal_review_evidence e WHERE e.review_id = content_removal_reviews.id)
RETURNING id, recording_id, scope, library, summary, created_at_ms, revision, cancelled_at_ms
