INSERT INTO meeting_assistance_automatic(recording_id,finalization_id,kind,started_at)
SELECT ?1, ?2, ?3, ?4
WHERE NOT EXISTS (
    SELECT 1 FROM content_removal_intents WHERE recording_id = ?1 AND state = 'prepared'
)
ON CONFLICT(recording_id,finalization_id,kind) DO NOTHING
