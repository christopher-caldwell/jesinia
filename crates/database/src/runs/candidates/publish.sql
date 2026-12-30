INSERT INTO transcript_members(recording_id, slot, kind, source_id)
SELECT s.recording_id, slot.name, 'run', s.run_id
FROM transcript_candidate_sources s
CROSS JOIN (SELECT 'original' AS name UNION ALL SELECT 'current') slot
WHERE s.candidate_id = ?1
