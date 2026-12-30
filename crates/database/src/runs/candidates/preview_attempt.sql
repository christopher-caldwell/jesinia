SELECT id, status,
       json_extract(data, '$.model') AS "model!: String",
       json_extract(data, '$.model_revision') AS "model_revision!: String",
       json_extract(data, '$.started_at') AS "started_at!: String",
       json_extract(data, '$.completed_at') AS "completed_at: String",
       json_extract(data, '$.error') AS "error: String",
       json_extract(data, '$.configuration.request') AS "request!: String",
       json_extract(data, '$.configuration.retry_of_run_id') AS "retry_of_run_id: String",
       json_extract(data, '$.configuration.meeting_finalization_id') AS "finalization_id: String",
       json_extract(data, '$.configuration.meeting_analysis_id') AS "analysis_id: String"
FROM runs WHERE id = ?1 AND recording_id = ?2
