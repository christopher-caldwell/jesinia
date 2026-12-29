SELECT count(*) AS "references!: i64"
FROM json_each(?2) AS reference
CROSS JOIN runs r ON r.id = reference.value
WHERE r.recording_id = ?1
