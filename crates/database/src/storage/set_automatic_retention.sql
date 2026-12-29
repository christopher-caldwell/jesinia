UPDATE content_retention_policy SET enabled_token = ?1
WHERE id = 1 AND (?1 IS NULL OR (revision = ?2 AND evidence_revision = ?3))
