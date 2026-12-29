SELECT EXISTS (
    SELECT 1 FROM content_removal_intents WHERE recording_id = ?1 AND state = 'prepared'
) AS "blocked!: bool"
