-- Retire evidence taught from this turn for anyone it no longer belongs to.
DELETE FROM voice_examples WHERE source_segment_id=?1 AND (?2 IS NULL OR profile_id<>?2)
