UPDATE speaker_decision_queue
SET status = 'claimed',
    attempts = attempts + 1,
    claim_owner = ?1,
    claim_token = ?2,
    claimed_at = ?3,
    claim_expires_at = ?4
WHERE sequence = (
    SELECT sequence FROM speaker_decision_queue
    WHERE status = 'queued'
    ORDER BY sequence
    LIMIT 1
)
RETURNING id,
          recording_id,
          status,
          attempts,
          claim_owner AS "claim_owner?: String",
          claim_token AS "claim_token?: String",
          claimed_at AS "claimed_at?: String",
          claim_expires_at AS "claim_expires_at?: String",
          cancelled_at AS "cancelled_at?: String",
          settled_at AS "settled_at?: String",
          outcome AS "outcome?: String",
          data
