-- Exact review receipts and their private payload have independent lifetimes
-- from the scoped evidence generation. Receipt updates never rewrite payloads.
CREATE TABLE content_removal_reviews (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 36),
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE RESTRICT,
    scope TEXT NOT NULL CHECK (scope IN ('transcript_only', 'whole_recording')),
    library TEXT NOT NULL CHECK (length(CAST(library AS BLOB)) <= 65536 AND json_valid(library)),
    summary TEXT NOT NULL CHECK (length(CAST(summary AS BLOB)) <= 4096 AND json_valid(summary)),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    revision INTEGER NOT NULL DEFAULT 0,
    cancelled_at_ms INTEGER,
    CHECK ((revision = 0 AND cancelled_at_ms IS NULL)
        OR (revision = 1 AND cancelled_at_ms IS NOT NULL AND cancelled_at_ms >= created_at_ms))
) STRICT;

CREATE INDEX content_removal_reviews_recording ON content_removal_reviews(recording_id, scope, id);

CREATE TABLE content_removal_review_evidence (
    review_id TEXT PRIMARY KEY NOT NULL REFERENCES content_removal_reviews(id) ON DELETE CASCADE,
    format_version INTEGER NOT NULL CHECK (format_version > 0),
    payload BLOB NOT NULL CHECK (length(payload) BETWEEN 1 AND 67108864),
    digest BLOB NOT NULL CHECK (length(digest) = 32)
) STRICT;

CREATE TRIGGER content_removal_review_cancel_only
BEFORE UPDATE ON content_removal_reviews
WHEN OLD.revision <> 0 OR NEW.revision <> 1 OR NEW.id IS NOT OLD.id
    OR NEW.recording_id IS NOT OLD.recording_id OR NEW.scope IS NOT OLD.scope
    OR NEW.library IS NOT OLD.library OR NEW.summary IS NOT OLD.summary
    OR NEW.created_at_ms IS NOT OLD.created_at_ms
BEGIN
    SELECT RAISE(ABORT, 'content removal review snapshot is immutable');
END;

CREATE TRIGGER content_removal_review_evidence_immutable
BEFORE UPDATE ON content_removal_review_evidence
BEGIN
    SELECT RAISE(ABORT, 'content removal review evidence is immutable');
END;
