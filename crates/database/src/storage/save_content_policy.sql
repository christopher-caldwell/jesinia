UPDATE content_retention_policy
SET data = ?1, policy_updated_at = ?2, revision = revision + 1
WHERE id = 1 AND revision = ?3
RETURNING revision, data, policy_updated_at
