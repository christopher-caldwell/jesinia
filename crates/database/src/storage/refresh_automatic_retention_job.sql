UPDATE automatic_retention_jobs
SET enabled_token = ?2, evidence_revision = ?3, due_at_ms = ?4
WHERE operation_id = ?1
AND EXISTS (SELECT 1 FROM content_retention_policy
    WHERE id = 1 AND enabled_token = ?2 AND evidence_revision = ?3 AND revision = ?5)
