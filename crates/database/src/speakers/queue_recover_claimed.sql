UPDATE speaker_decision_queue
SET status = 'queued',
    claim_owner = NULL,
    claim_token = NULL,
    claimed_at = NULL
WHERE status = 'claimed'
