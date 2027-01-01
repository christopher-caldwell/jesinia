SELECT MIN(claim_expires_at) AS "expires_at?: String"
FROM speaker_decision_queue
WHERE status = 'claimed'
