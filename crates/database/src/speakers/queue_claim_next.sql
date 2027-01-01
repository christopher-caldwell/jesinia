UPDATE speaker_decision_queue
SET status = 'claimed',
    attempts = attempts + 1,
    claim_owner = ?1,
    claim_token = ?2,
    claimed_at = ?3
WHERE sequence = (
    SELECT sequence FROM speaker_decision_queue
    WHERE status = 'queued'
    ORDER BY sequence
    LIMIT 1
)
RETURNING id, recording_id, status, attempts, claim_owner, claim_token, claimed_at,
          cancelled_at, settled_at, outcome, data
