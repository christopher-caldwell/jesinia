SELECT profile_id AS "profile_id!: String",
       COUNT(*) AS "examples!: i64",
       COUNT(DISTINCT json_extract(data, '$.recording_id')) AS "recordings!: i64"
FROM voice_examples
GROUP BY profile_id
