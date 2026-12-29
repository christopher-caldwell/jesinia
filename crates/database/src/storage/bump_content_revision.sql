UPDATE content_retention_policy
SET revision = revision + 1
WHERE id = 1 AND revision = ?1
RETURNING revision
