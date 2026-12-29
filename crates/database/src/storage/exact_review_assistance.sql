SELECT json_array(recording_id, finalization_id, kind, started_at, outcome) AS "header!: String",
       NULL AS "body?: String",
       coalesce((0), 0) AS "invalid!: bool"
FROM meeting_assistance_automatic WHERE recording_id = ?1 ORDER BY finalization_id, kind
