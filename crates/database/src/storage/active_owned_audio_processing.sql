SELECT EXISTS (
    SELECT 1 FROM runs WHERE recording_id = ?1 AND status = 'running'
) AS "active!: bool"
