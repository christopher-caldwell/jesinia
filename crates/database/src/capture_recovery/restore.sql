DELETE FROM capture_recovery_exclusions
WHERE recording_id = ?1 AND state = 'dismissed'
    AND NOT EXISTS (SELECT 1 FROM recordings WHERE id = ?1)
