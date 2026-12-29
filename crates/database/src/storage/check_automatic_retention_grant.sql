SELECT NOT EXISTS (
    SELECT 1 FROM automatic_retention_grants WHERE operation_id = ?1
        AND NOT (allowed AND (NOT ?2 OR current_evidence))
) AS "allowed!: bool"
