SELECT recording_id,
       json_extract(data, '$.configuration.transcript_candidate.candidate_id') AS "candidate_id!: String",
       json_extract(data, '$.configuration.transcript_initialization') AS "initialization: String"
FROM runs
WHERE id = ?1
  AND json_type(data, '$.configuration.transcript_candidate.candidate_id') = 'text'
