-- A continuation observes the same stored evidence generation across connections.
ALTER TABLE content_retention_policy
    ADD COLUMN evidence_revision INTEGER NOT NULL DEFAULT 0
    CHECK (typeof(evidence_revision) = 'integer' AND evidence_revision >= 0);

CREATE INDEX dictations_recording_id ON dictations(recording_id, id);
CREATE INDEX runs_recording_status ON runs(recording_id, status, id);

CREATE TRIGGER content_evidence_recordings_insert
AFTER INSERT ON recordings
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_recordings_update
AFTER UPDATE OF id, source_key, source_kind, created_at, metadata ON recordings
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_recordings_delete
AFTER DELETE ON recordings
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_tracks_insert
AFTER INSERT ON tracks
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_tracks_update
AFTER UPDATE OF id, recording_id, data ON tracks
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_tracks_delete
AFTER DELETE ON tracks
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_dictations_insert
AFTER INSERT ON dictations
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_dictations_update
AFTER UPDATE OF id, recording_id, data ON dictations
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_dictations_delete
AFTER DELETE ON dictations
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_runs_insert
AFTER INSERT ON runs
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_runs_update
AFTER UPDATE OF id, recording_id, kind, status, data ON runs
WHEN OLD.id IS NOT NEW.id OR OLD.recording_id IS NOT NEW.recording_id
     OR OLD.kind IS NOT NEW.kind OR OLD.status IS NOT NEW.status
     OR (NEW.status = 'completed' AND OLD.data IS NOT NEW.data)
     OR json_extract(OLD.data, '$.configuration.transcript_candidate')
         IS NOT json_extract(NEW.data, '$.configuration.transcript_candidate')
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_runs_delete
AFTER DELETE ON runs
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_state_insert
AFTER INSERT ON transcript_state
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_state_update
AFTER UPDATE OF recording_id, revision, correction_sequence, current_ambiguous ON transcript_state
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_state_delete
AFTER DELETE ON transcript_state
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_candidates_insert
AFTER INSERT ON transcript_candidates
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_candidates_update
AFTER UPDATE OF id, recording_id ON transcript_candidates
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_candidates_delete
AFTER DELETE ON transcript_candidates
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_candidate_decisions_insert
AFTER INSERT ON transcript_candidate_decisions
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_candidate_decisions_update
AFTER UPDATE OF recording_id, candidate_id, decision, resulting_revision, run_ids ON transcript_candidate_decisions
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_candidate_decisions_delete
AFTER DELETE ON transcript_candidate_decisions
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_members_insert
AFTER INSERT ON transcript_members
WHEN NEW.slot = 'current' AND (NEW.kind = 'run' OR NOT EXISTS (
    SELECT 1 FROM transcript_members
    WHERE recording_id = NEW.recording_id AND slot = 'current' AND kind = 'import'
      AND source_id <> NEW.source_id
))
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_segments_insert
AFTER INSERT ON segments
WHEN EXISTS (
    SELECT 1 FROM transcript_members
    WHERE recording_id = NEW.recording_id AND slot = 'current' AND kind = 'run' AND source_id = NEW.run_id
) AND NOT EXISTS (
    SELECT 1 FROM segments
    WHERE recording_id = NEW.recording_id AND run_id = NEW.run_id AND id <> NEW.id
)
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_members_delete
AFTER DELETE ON transcript_members
WHEN OLD.slot = 'current' AND (OLD.kind = 'run' OR NOT EXISTS (
    SELECT 1 FROM transcript_members
    WHERE recording_id = OLD.recording_id AND slot = 'current' AND kind = 'import'
      AND source_id <> OLD.source_id
))
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_segments_delete
AFTER DELETE ON segments
WHEN EXISTS (
    SELECT 1 FROM transcript_members
    WHERE recording_id = OLD.recording_id AND slot = 'current' AND kind = 'run' AND source_id = OLD.run_id
) AND NOT EXISTS (
    SELECT 1 FROM segments
    WHERE recording_id = OLD.recording_id AND run_id = OLD.run_id AND id <> OLD.id
)
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_members_update
AFTER UPDATE ON transcript_members
WHEN OLD.slot = 'current' OR NEW.slot = 'current'
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_segments_update
AFTER UPDATE OF id, run_id, recording_id ON segments
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;
