-- An example can rest on several turns. Each contributor names one turn and the
-- speaker decision it rested on. An example with none was verified on its own.
CREATE TABLE voice_example_sources (
    example_id TEXT NOT NULL REFERENCES voice_examples(id) ON DELETE CASCADE,
    segment_id TEXT NOT NULL,
    decision_id TEXT NOT NULL,
    PRIMARY KEY (example_id, segment_id)
) WITHOUT ROWID;
CREATE INDEX voice_example_sources_segment ON voice_example_sources(segment_id);

INSERT INTO voice_example_sources(example_id, segment_id, decision_id)
SELECT id, source_segment_id, source_decision_id FROM voice_examples
WHERE source_segment_id IS NOT NULL;

-- One record of provenance. The newer column goes first, as its check names both.
DROP INDEX voice_examples_source_segment;
ALTER TABLE voice_examples DROP COLUMN source_decision_id;
ALTER TABLE voice_examples DROP COLUMN source_segment_id;
