SELECT json_array(recording_id, revision, correction_sequence, current_ambiguous, history_ambiguous) AS "header!: String",
       NULL AS "body?: String",
       coalesce((0), 0) AS "invalid!: bool"
FROM transcript_state WHERE recording_id = ?1
