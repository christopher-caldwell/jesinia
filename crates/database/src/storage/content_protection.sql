SELECT recordings.id AS recording_id,
       COALESCE(content_protection.keep_indefinitely, 0) AS "keep_indefinitely!: bool",
       content_retention_policy.revision
FROM recordings
JOIN content_retention_policy ON content_retention_policy.id = 1
LEFT JOIN content_protection ON content_protection.recording_id = recordings.id
WHERE recordings.id = ?1
