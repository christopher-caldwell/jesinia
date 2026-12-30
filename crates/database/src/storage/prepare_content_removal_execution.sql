UPDATE content_removal_intents SET state = 'prepared', prepared_at_ms = ?2
WHERE operation_id = ?1 AND state = 'pending' AND authorized_at_ms <= ?2
    AND NOT EXISTS (SELECT 1 FROM runs r
                    WHERE r.recording_id = content_removal_intents.recording_id AND r.status = 'running')
    AND NOT EXISTS (SELECT 1 FROM meeting_assistance_automatic a
                    WHERE a.recording_id = content_removal_intents.recording_id AND a.outcome IS NULL)
RETURNING operation_id
