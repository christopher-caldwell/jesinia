-- Retire evidence this turn contributed to for anyone it no longer belongs to.
DELETE FROM voice_examples
WHERE id IN (SELECT example_id FROM voice_example_sources WHERE segment_id=?1)
    AND (?2 IS NULL OR profile_id<>?2)
