SELECT json_array(r.id, p.keep_indefinitely, c.state) AS "header!: String",
       NULL AS "body?: String", 0 AS "invalid!: bool"
FROM recordings r
LEFT JOIN content_protection p ON p.recording_id = r.id
LEFT JOIN capture_recovery_exclusions c ON c.recording_id = r.id
WHERE r.id = ?1
