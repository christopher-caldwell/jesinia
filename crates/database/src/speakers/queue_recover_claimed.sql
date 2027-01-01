UPDATE speaker_decision_queue
SET status = 'queued',
    claim_owner = NULL,
    claim_token = NULL,
    claimed_at = NULL,
    claim_expires_at = NULL
WHERE status = 'claimed' AND claim_expires_at <= ?1
