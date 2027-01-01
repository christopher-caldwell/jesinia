UPDATE speaker_decision_queue
SET status = 'settled',
    settled_at = ?3,
    outcome = ?4,
    claim_owner = NULL,
    claim_token = NULL,
    claimed_at = NULL,
    claim_expires_at = NULL
WHERE id = ?1 AND status = 'claimed' AND claim_token = ?2
