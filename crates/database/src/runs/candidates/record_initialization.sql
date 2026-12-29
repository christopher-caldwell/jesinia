UPDATE runs SET data = json_set(data, '$.configuration.transcript_initialization', json(?2))
WHERE id = ?1 AND status = 'completed'
