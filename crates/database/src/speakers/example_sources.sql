-- No row means no such example. One empty row means it has no contributors.
SELECT source.segment_id AS "segment_id?", source.decision_id AS "decision_id?"
FROM voice_examples example
LEFT JOIN voice_example_sources source ON source.example_id=example.id
WHERE example.id=?1
ORDER BY source.segment_id
