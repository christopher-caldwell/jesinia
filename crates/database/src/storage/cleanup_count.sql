SELECT COUNT(*) AS "versions!: i64" FROM (
    SELECT 1 FROM transcript_cleanup_versions WHERE recording_id = ?1 ORDER BY sequence LIMIT ?2
)
