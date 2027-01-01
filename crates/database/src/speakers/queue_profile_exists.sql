SELECT EXISTS (
    SELECT 1 FROM speaker_profiles WHERE id = ?1
) AS "present!: bool"
