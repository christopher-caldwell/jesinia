SELECT r.id, r.recording_id, r.scope, r.library, r.summary,
       r.created_at_ms, r.revision, r.cancelled_at_ms
FROM content_removal_reviews r
WHERE r.id = ?1
  AND EXISTS (SELECT 1 FROM content_removal_review_evidence e WHERE e.review_id = r.id)
