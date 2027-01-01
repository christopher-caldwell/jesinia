SELECT EXISTS (
    SELECT 1 FROM speaker_decision_queue WHERE status IN ('queued', 'claimed')
) AS "pending!: bool"
