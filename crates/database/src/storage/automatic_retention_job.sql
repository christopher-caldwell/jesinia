SELECT operation_id, review_id
FROM automatic_retention_jobs
WHERE recording_id = ?1 AND kind = ?2
