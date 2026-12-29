-- Preview-only libraries, including upgraded libraries, start disabled.
ALTER TABLE content_retention_policy ADD COLUMN enabled_token TEXT;
CREATE TRIGGER content_retention_disable_on_policy_save
AFTER UPDATE OF data ON content_retention_policy
BEGIN
    UPDATE content_retention_policy SET enabled_token = NULL WHERE id = NEW.id;
END;

-- A job names only approvals created by an automatic run. A manual review
-- cannot be adopted by the scheduler. Evidence is refreshed before resume.
CREATE TABLE automatic_retention_jobs (
    operation_id TEXT PRIMARY KEY NOT NULL,
    review_id TEXT,
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('audio', 'transcript')),
    enabled_token TEXT NOT NULL,
    evidence_revision INTEGER NOT NULL,
    due_at_ms INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX automatic_retention_active_job
ON automatic_retention_jobs(recording_id, kind);

-- Scoped grants are checked in the same writer as each operation boundary.
-- Clearing locators is the first irreversible audio step. Until then even an
-- unrelated evidence revision invalidates the grant and requires a fresh read.
CREATE VIEW automatic_retention_grants AS
SELECT j.operation_id, j.kind,
       (p.enabled_token IS j.enabled_token
          AND CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER) >= j.due_at_ms
          AND NOT EXISTS (SELECT 1 FROM content_protection q
              WHERE q.recording_id = j.recording_id AND q.keep_indefinitely = 1)) AS allowed,
       (j.evidence_revision = p.evidence_revision) AS current_evidence
FROM automatic_retention_jobs j CROSS JOIN content_retention_policy p WHERE p.id = 1;

CREATE TRIGGER automatic_retention_guard_audio_reservation
BEFORE INSERT ON owned_audio_removal_intents
WHEN EXISTS (SELECT 1 FROM automatic_retention_grants
    WHERE operation_id = NEW.plan_id AND kind = 'audio' AND NOT (allowed AND current_evidence))
BEGIN
    SELECT RAISE(ABORT, 'automatic audio approval changed');
END;

CREATE TRIGGER automatic_retention_guard_audio_transfer
BEFORE UPDATE OF state ON owned_audio_recovery_entries
WHEN NEW.state = 'moving' AND EXISTS (SELECT 1 FROM automatic_retention_grants
    WHERE operation_id = NEW.plan_id AND kind = 'audio' AND NOT (allowed AND current_evidence))
BEGIN
    SELECT RAISE(ABORT, 'automatic audio approval changed');
END;

CREATE TRIGGER automatic_retention_guard_audio_settlement
BEFORE UPDATE OF settled_at_ms ON owned_audio_removal_intents
WHEN OLD.settled_at_ms IS NULL AND NEW.settled_at_ms IS NOT NULL
    AND EXISTS (SELECT 1 FROM automatic_retention_grants
        WHERE operation_id = NEW.plan_id AND kind = 'audio' AND NOT (allowed AND current_evidence))
BEGIN
    SELECT RAISE(ABORT, 'automatic audio approval changed');
END;

CREATE TRIGGER automatic_retention_guard_transcript_start
BEFORE INSERT ON transcript_deletions
WHEN EXISTS (SELECT 1 FROM automatic_retention_grants
    WHERE operation_id = NEW.operation_id AND kind = 'transcript' AND NOT (allowed AND current_evidence))
BEGIN
    SELECT RAISE(ABORT, 'automatic transcript approval changed');
END;

CREATE TRIGGER automatic_retention_guard_transcript_intent
BEFORE INSERT ON content_removal_intents
WHEN EXISTS (
    SELECT 1 FROM automatic_retention_jobs j
    LEFT JOIN automatic_retention_grants g ON g.operation_id = j.operation_id
    WHERE j.operation_id = NEW.operation_id AND (
        j.kind <> 'transcript' OR j.recording_id <> NEW.recording_id OR j.review_id IS NOT NEW.review_id
        OR NOT (g.allowed AND g.current_evidence)
        OR NOT EXISTS (SELECT 1 FROM content_removal_reviews r WHERE r.id = NEW.review_id AND r.scope = 'transcript_only')
    )
)
BEGIN
    SELECT RAISE(ABORT, 'automatic transcript approval changed');
END;

CREATE TRIGGER automatic_retention_guard_transcript_preparation
BEFORE UPDATE OF state ON content_removal_intents
WHEN NEW.state = 'prepared' AND EXISTS (SELECT 1 FROM automatic_retention_grants
    WHERE operation_id = NEW.operation_id AND kind = 'transcript' AND NOT (allowed AND current_evidence))
BEGIN
    SELECT RAISE(ABORT, 'automatic transcript approval changed');
END;
