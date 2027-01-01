INSERT INTO transcript_cleanup_preferences(singleton, revision, data)
SELECT 1, ?1 + 1, ?2
WHERE ?1 = 0 OR EXISTS (
    SELECT 1 FROM transcript_cleanup_preferences WHERE singleton = 1 AND revision = ?1
)
ON CONFLICT(singleton) DO UPDATE SET revision = excluded.revision, data = excluded.data
WHERE transcript_cleanup_preferences.revision = ?1
