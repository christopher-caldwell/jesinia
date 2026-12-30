INSERT INTO content_removal_reviews
    (id, recording_id, scope, library, summary, created_at_ms)
VALUES (?1, ?2, ?3, ?4, ?5, ?6)
RETURNING id, recording_id, scope, library, summary, created_at_ms, revision, cancelled_at_ms
