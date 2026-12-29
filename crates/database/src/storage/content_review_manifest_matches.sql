SELECT EXISTS (
    SELECT 1 FROM content_removal_review_evidence WHERE review_id = ?1
        AND format_version = ?2 AND digest = ?3 AND payload = ?4
) AS "matches!: bool"
