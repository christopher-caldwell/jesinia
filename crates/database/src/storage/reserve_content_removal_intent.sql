INSERT INTO content_removal_intents
    (operation_id, review_id, recording_id, review_revision, format_version, reviewed_digest, authorized_at_ms)
SELECT ?1, r.id, r.recording_id, r.revision, e.format_version, e.digest, ?4
FROM content_removal_reviews r
JOIN content_removal_review_evidence e ON e.review_id = r.id
WHERE r.id = ?2 AND r.revision = ?3 AND r.cancelled_at_ms IS NULL AND r.created_at_ms <= ?4
    AND NOT EXISTS (SELECT 1 FROM content_removal_intents i
                    WHERE i.recording_id = r.recording_id AND i.state IN ('pending', 'prepared'))
    AND NOT EXISTS (SELECT 1 FROM owned_audio_removal_intents a
                    WHERE a.recording_id = r.recording_id AND a.restored_at_ms IS NULL AND a.released_at_ms IS NULL)
RETURNING operation_id
