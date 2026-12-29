INSERT INTO transcript_members(recording_id, slot, kind, source_id)
SELECT s.recording_id, slots.slot, 'import', s.id
FROM segments s
CROSS JOIN (SELECT 'original' AS slot UNION ALL SELECT 'current') slots
WHERE s.recording_id = ?1 AND s.run_id = 'import:' || ?1
