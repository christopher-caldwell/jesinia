UPDATE recordings SET generated_title=?4
WHERE id=?1 AND source_title=?2 AND generated_title IS ?3 AND title_override IS NULL
