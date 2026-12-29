INSERT INTO owned_audio_removal_intents
    (plan_id, recording_id, reviewed_digest, evidence, intended_at_ms)
SELECT p.id, p.recording_id, p.digest, p.evidence, ?5
FROM owned_audio_removal_plans p
JOIN content_retention_policy c ON c.id = 1
WHERE p.id = ?1 AND p.digest = ?2 AND p.cancelled_at_ms IS NULL
    AND c.revision = ?3 AND c.evidence_revision = ?4
    AND NOT EXISTS (
        SELECT 1 FROM runs WHERE recording_id = p.recording_id AND status = 'running'
    )
    AND NOT EXISTS (
        SELECT 1 FROM owned_audio_removal_intents i WHERE (i.recording_id = p.recording_id AND i.restored_at_ms IS NULL AND i.released_at_ms IS NULL) OR i.plan_id = p.id
    )
    AND NOT EXISTS (SELECT 1 FROM content_removal_intents i
                    WHERE i.recording_id = p.recording_id AND i.state IN ('pending', 'prepared'))
RETURNING plan_id
