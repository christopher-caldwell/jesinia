UPDATE content_removal_intents SET state = 'withdrawn', withdrawn_at_ms = ?2
WHERE operation_id = ?1 AND state = 'pending' AND authorized_at_ms <= ?2
RETURNING operation_id
