-- Scope dependency reads and invalidate previews when measured evidence changes.
CREATE INDEX voice_examples_recording_ref ON voice_examples(json_extract(data, '$.recording_id'));
CREATE INDEX voice_examples_track_ref ON voice_examples(json_extract(data, '$.track_id'));
CREATE INDEX voice_examples_uncertain_ref ON voice_examples(id)
WHERE json_type(data, '$.recording_id') IS NOT 'text'
   OR length(trim(json_extract(data, '$.recording_id'))) = 0
   OR json_type(data, '$.track_id') IS NOT 'text'
   OR length(trim(json_extract(data, '$.track_id'))) = 0;

CREATE INDEX meeting_assistance_unfinished ON meeting_assistance_automatic(recording_id)
WHERE outcome IS NULL;

CREATE TRIGGER content_evidence_voice_examples_insert
AFTER INSERT ON voice_examples
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_voice_examples_update
AFTER UPDATE OF data ON voice_examples
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_voice_examples_delete
AFTER DELETE ON voice_examples
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_meeting_notes_revisions_insert
AFTER INSERT ON meeting_notes_revisions
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_meeting_notes_revisions_update
AFTER UPDATE OF recording_id ON meeting_notes_revisions
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_meeting_notes_revisions_delete
AFTER DELETE ON meeting_notes_revisions
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_meeting_assistance_automatic_insert
AFTER INSERT ON meeting_assistance_automatic
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_meeting_assistance_automatic_update
AFTER UPDATE OF recording_id, outcome ON meeting_assistance_automatic
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_meeting_assistance_automatic_delete
AFTER DELETE ON meeting_assistance_automatic
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

DROP TRIGGER content_evidence_transcript_members_insert;
CREATE TRIGGER content_evidence_transcript_members_insert
AFTER INSERT ON transcript_members
WHEN NEW.slot = 'current'
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

DROP TRIGGER content_evidence_transcript_members_delete;
CREATE TRIGGER content_evidence_transcript_members_delete
AFTER DELETE ON transcript_members
WHEN OLD.slot = 'current'
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

DROP TRIGGER content_evidence_segments_insert;
CREATE TRIGGER content_evidence_segments_insert
AFTER INSERT ON segments
WHEN EXISTS (
    SELECT 1 FROM transcript_members
    WHERE recording_id = NEW.recording_id AND slot = 'current' AND kind = 'run' AND source_id = NEW.run_id
) OR EXISTS (
    SELECT 1 FROM transcript_members
    WHERE recording_id = NEW.recording_id AND slot = 'current' AND kind = 'import' AND source_id = NEW.id
)
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

DROP TRIGGER content_evidence_segments_delete;
CREATE TRIGGER content_evidence_segments_delete
AFTER DELETE ON segments
WHEN EXISTS (
    SELECT 1 FROM transcript_members
    WHERE recording_id = OLD.recording_id AND slot = 'current' AND kind = 'run' AND source_id = OLD.run_id
) OR EXISTS (
    SELECT 1 FROM transcript_members
    WHERE recording_id = OLD.recording_id AND slot = 'current' AND kind = 'import' AND source_id = OLD.id
)
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_current_segment_data
AFTER UPDATE OF data ON segments
WHEN EXISTS (
    SELECT 1 FROM transcript_members
    WHERE recording_id = NEW.recording_id AND slot = 'current' AND kind = 'run' AND source_id = NEW.run_id
) OR EXISTS (
    SELECT 1 FROM transcript_members
    WHERE recording_id = NEW.recording_id AND slot = 'current' AND kind = 'import' AND source_id = NEW.id
)
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;
