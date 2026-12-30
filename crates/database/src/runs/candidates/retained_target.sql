SELECT json_extract(s.data, '$.text') AS "original_text!: String",
       json_extract(s.data, '$.speaker_claim') AS "original_speaker_claim: String",
       s.start_ms,
       (SELECT count(*) FROM corrections c WHERE c.segment_id = s.id) AS "total_events!: i64"
FROM segments s
WHERE s.recording_id = ?1 AND s.id = ?2
