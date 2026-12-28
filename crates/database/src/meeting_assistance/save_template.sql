INSERT INTO meeting_notes_templates(id,name,data) VALUES (?1,?2,?3)
ON CONFLICT(id) DO UPDATE SET name=excluded.name,data=excluded.data
