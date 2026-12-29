INSERT INTO capture_recovery_exclusions(recording_id, state)
SELECT ?1, 'dismissed'
WHERE NOT EXISTS (SELECT 1 FROM recordings WHERE id = ?1)
ON CONFLICT(recording_id) DO NOTHING
