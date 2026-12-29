INSERT INTO transcript_members(recording_id, slot, kind, source_id)
SELECT recording_id, 'current', kind, source_id
FROM transcript_members WHERE recording_id = ?1 AND slot = 'original'
