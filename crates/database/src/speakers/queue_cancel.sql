UPDATE speaker_decision_queue
SET status = 'cancelled',
    cancelled_at = ?2,
    claim_owner = NULL,
    claim_token = NULL,
    claimed_at = NULL,
    claim_expires_at = NULL
WHERE id = ?1 AND status IN ('queued', 'claimed')
