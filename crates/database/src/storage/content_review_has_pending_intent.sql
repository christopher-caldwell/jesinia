SELECT EXISTS (
    SELECT 1 FROM content_removal_intents WHERE review_id = ?1 AND state IN ('pending', 'prepared')
) AS "pending!: bool"
