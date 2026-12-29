SELECT CASE
    WHEN instr(lower(coalesce(title_override, generated_title, source_title)), lower(?2)) > 0 THEN 1
    ELSE EXISTS (
        SELECT 1 FROM current_transcript_search_text
        WHERE recording_id = ?1 AND instr(lower(text), lower(?2)) > 0
    )
END AS "matches!: bool"
FROM recordings WHERE id = ?1
