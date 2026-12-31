-- An example taught from one transcript turn names that turn and the speaker
-- decision it rested on. Manual and earlier examples have neither and are never
-- linked afterwards.
ALTER TABLE voice_examples ADD COLUMN source_segment_id TEXT;
ALTER TABLE voice_examples ADD COLUMN source_decision_id TEXT
    CHECK ((source_decision_id IS NULL) = (source_segment_id IS NULL));
CREATE INDEX voice_examples_source_segment ON voice_examples(source_segment_id)
    WHERE source_segment_id IS NOT NULL;
