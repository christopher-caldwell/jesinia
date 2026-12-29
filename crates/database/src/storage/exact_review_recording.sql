SELECT json_array(id, source_key, source_kind, source_title, title_override, generated_title, created_at, duration_ms, metadata) AS "header!: String",
       original AS "body?: String",
       coalesce((0), 0) AS "invalid!: bool"
FROM recordings WHERE id = ?1
