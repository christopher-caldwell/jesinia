UPDATE content_removal_intents SET state = 'aborted', aborted_at_ms = ?2
WHERE operation_id = ?1 AND state = 'prepared' AND prepared_at_ms <= ?2
AND NOT EXISTS (SELECT 1 FROM transcript_deletions WHERE operation_id = ?1)
RETURNING operation_id
