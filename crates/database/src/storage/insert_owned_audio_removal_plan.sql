INSERT INTO owned_audio_removal_plans (id, recording_id, evidence, digest)
SELECT ?1, ?2, ?3, ?4
FROM content_retention_policy
WHERE id = 1 AND revision = ?5 AND evidence_revision = ?6
    AND NOT EXISTS (SELECT 1 FROM owned_audio_removal_intents WHERE recording_id = ?2 AND restored_at_ms IS NULL AND released_at_ms IS NULL)
RETURNING id
