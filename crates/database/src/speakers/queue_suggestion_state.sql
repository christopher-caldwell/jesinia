SELECT
    EXISTS (
        SELECT 1 FROM speaker_suggestions s
        WHERE s.id = ?1 AND s.recording_id = ?2
    ) AS "present!: bool",
    (
        SELECT COUNT(*) FROM suggestion_resolutions r
        WHERE r.suggestion_id = ?1
    ) AS "resolutions!: i64"
