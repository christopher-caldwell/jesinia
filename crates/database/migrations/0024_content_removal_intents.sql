CREATE UNIQUE INDEX content_review_manifest_binding
ON content_removal_review_evidence(review_id, format_version, digest);

CREATE TABLE content_removal_intents (
    operation_id TEXT PRIMARY KEY NOT NULL CHECK (length(operation_id) = 36 AND operation_id <> review_id),
    review_id TEXT NOT NULL REFERENCES content_removal_reviews(id) ON DELETE RESTRICT,
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE RESTRICT,
    review_revision INTEGER NOT NULL CHECK (review_revision >= 0),
    format_version INTEGER NOT NULL,
    reviewed_digest BLOB NOT NULL CHECK (length(reviewed_digest) = 32),
    authorized_at_ms INTEGER NOT NULL CHECK (authorized_at_ms >= 0),
    state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'withdrawn')),
    withdrawn_at_ms INTEGER,
    CHECK ((state = 'pending' AND withdrawn_at_ms IS NULL)
        OR (state = 'withdrawn' AND withdrawn_at_ms IS NOT NULL AND withdrawn_at_ms >= authorized_at_ms)),
    FOREIGN KEY (review_id, format_version, reviewed_digest)
        REFERENCES content_removal_review_evidence(review_id, format_version, digest) ON DELETE RESTRICT
) STRICT;

CREATE UNIQUE INDEX content_removal_one_pending_recording
ON content_removal_intents(recording_id) WHERE state = 'pending';
CREATE INDEX content_removal_pending_operations
ON content_removal_intents(operation_id) WHERE state = 'pending';
CREATE INDEX content_removal_intents_review
ON content_removal_intents(review_id, state);

-- The two protocols share SQLite's serialized writer. These checks also cover
-- direct writes and old audio writers that do not query the new reservation.
CREATE TRIGGER content_removal_authorized_review_only
BEFORE INSERT ON content_removal_intents
WHEN NEW.state <> 'pending'
    OR NOT EXISTS (
        SELECT 1 FROM content_removal_reviews r WHERE r.id = NEW.review_id
            AND r.recording_id = NEW.recording_id AND r.cancelled_at_ms IS NULL
            AND r.revision = NEW.review_revision AND r.created_at_ms <= NEW.authorized_at_ms
    )
    OR EXISTS (
        SELECT 1 FROM owned_audio_removal_intents a WHERE a.recording_id = NEW.recording_id
            AND a.restored_at_ms IS NULL AND a.released_at_ms IS NULL
    )
BEGIN
    SELECT RAISE(ABORT, 'content removal reservation conflicts with review or audio intent');
END;

CREATE TRIGGER audio_removal_respects_content_reservation
BEFORE INSERT ON owned_audio_removal_intents
WHEN NEW.restored_at_ms IS NULL AND NEW.released_at_ms IS NULL AND EXISTS (
    SELECT 1 FROM content_removal_intents i WHERE i.recording_id = NEW.recording_id
        AND i.state = 'pending'
)
BEGIN
    SELECT RAISE(ABORT, 'recording has a pending content removal intent');
END;

CREATE TRIGGER audio_removal_update_respects_content_reservation
BEFORE UPDATE OF recording_id, restored_at_ms, released_at_ms ON owned_audio_removal_intents
WHEN NEW.restored_at_ms IS NULL AND NEW.released_at_ms IS NULL AND EXISTS (
    SELECT 1 FROM content_removal_intents i WHERE i.recording_id = NEW.recording_id
        AND i.state = 'pending'
)
BEGIN
    SELECT RAISE(ABORT, 'recording has a pending content removal intent');
END;

CREATE TRIGGER content_removal_intent_withdraw_only
BEFORE UPDATE ON content_removal_intents
WHEN OLD.state <> 'pending' OR NEW.state <> 'withdrawn'
    OR NEW.operation_id IS NOT OLD.operation_id OR NEW.review_id IS NOT OLD.review_id
    OR NEW.recording_id IS NOT OLD.recording_id OR NEW.review_revision IS NOT OLD.review_revision
    OR NEW.format_version IS NOT OLD.format_version OR NEW.reviewed_digest IS NOT OLD.reviewed_digest
    OR NEW.authorized_at_ms IS NOT OLD.authorized_at_ms
BEGIN
    SELECT RAISE(ABORT, 'content removal authorization is immutable');
END;

CREATE TRIGGER content_removal_keep_pending_intent
BEFORE DELETE ON content_removal_intents
WHEN OLD.state = 'pending'
BEGIN
    SELECT RAISE(ABORT, 'pending content removal intent requires withdrawal');
END;

CREATE TRIGGER content_review_respects_pending_intent
BEFORE UPDATE OF cancelled_at_ms ON content_removal_reviews
WHEN NEW.cancelled_at_ms IS NOT OLD.cancelled_at_ms AND EXISTS (
    SELECT 1 FROM content_removal_intents i WHERE i.review_id = OLD.id AND i.state = 'pending'
)
BEGIN
    SELECT RAISE(ABORT, 'content review has a pending intent');
END;
