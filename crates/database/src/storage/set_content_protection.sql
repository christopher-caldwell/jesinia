INSERT INTO content_protection (recording_id, keep_indefinitely)
SELECT id, ?2
FROM recordings
WHERE id = ?1
ON CONFLICT (recording_id) DO UPDATE SET keep_indefinitely = excluded.keep_indefinitely
RETURNING recording_id, keep_indefinitely AS "keep_indefinitely!: bool"
