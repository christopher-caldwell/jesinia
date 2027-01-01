SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table'
               AND name = 'transcript_cleanup_versions') AS "present!: bool"
