SELECT id, recording_id, status, attempts, claim_owner, claim_token, claimed_at,
       claim_expires_at, cancelled_at, settled_at, outcome, data
FROM speaker_decision_queue
WHERE recording_id = ?1
ORDER BY sequence
