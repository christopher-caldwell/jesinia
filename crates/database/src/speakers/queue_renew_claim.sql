UPDATE speaker_decision_queue
SET claim_expires_at = ?3
WHERE id = ?1 AND status = 'claimed' AND claim_token = ?2
