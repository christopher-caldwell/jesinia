-- Someone verified the same clip without a transcript decision.
UPDATE voice_examples SET source_segment_id=NULL, source_decision_id=NULL
WHERE id=?1 AND source_segment_id IS NOT NULL
