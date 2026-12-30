INSERT INTO automatic_retention_jobs(
    operation_id, review_id, recording_id, kind, enabled_token, evidence_revision, due_at_ms
)
SELECT ?1, ?2, ?3, ?4, p.enabled_token, p.evidence_revision, ?8
FROM content_retention_policy p
WHERE p.id = 1 AND p.enabled_token = ?5 AND p.revision = ?6 AND p.evidence_revision = ?7
ON CONFLICT DO NOTHING
