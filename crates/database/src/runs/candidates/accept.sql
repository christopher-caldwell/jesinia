INSERT INTO transcript_members(recording_id, slot, kind, source_id)
SELECT recording_id, 'current', 'run', run_id
FROM transcript_candidate_sources
WHERE candidate_id = ?1
