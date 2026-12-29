SELECT id, source_key, source_kind, source_title, title_override, generated_title, created_at, duration_ms, metadata FROM recordings
WHERE ?1 IS NULL OR instr(lower(coalesce(title_override, generated_title, source_title)), lower(?1)) > 0
 OR id IN (
     SELECT recording_id FROM current_transcript_search_text
     WHERE instr(lower(text), lower(?1)) > 0
 )
ORDER BY created_at DESC, id
