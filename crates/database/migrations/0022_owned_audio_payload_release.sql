ALTER TABLE owned_audio_removal_intents
ADD COLUMN released_at_ms INTEGER CHECK (
    released_at_ms IS NULL OR (settled_at_ms IS NOT NULL AND released_at_ms >= settled_at_ms)
);

DROP INDEX owned_audio_removal_live_recording;
DROP INDEX owned_audio_removal_live_plan;
CREATE UNIQUE INDEX owned_audio_removal_live_recording
ON owned_audio_removal_intents(recording_id)
WHERE restored_at_ms IS NULL AND released_at_ms IS NULL;
CREATE INDEX owned_audio_removal_live_plan
ON owned_audio_removal_intents(plan_id)
WHERE restored_at_ms IS NULL AND released_at_ms IS NULL;
-- Locator tombstones and write fences outlive the live reservation.
CREATE INDEX owned_audio_removal_settled_recording
ON owned_audio_removal_intents(recording_id)
WHERE restored_at_ms IS NULL AND settled_at_ms IS NOT NULL;

CREATE TABLE owned_audio_payload_releases (
    plan_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    original_parent TEXT NOT NULL CHECK (json_valid(original_parent)),
    staging_parent TEXT NOT NULL CHECK (json_valid(staging_parent)),
    intended_at_ms INTEGER NOT NULL CHECK (intended_at_ms >= 0),
    outcome TEXT CHECK (outcome IN ('verified_unlink', 'absence_after_intent')),
    completed_at_ms INTEGER,
    CHECK ((outcome IS NULL AND completed_at_ms IS NULL)
        OR (outcome IS NOT NULL AND completed_at_ms IS NOT NULL AND completed_at_ms >= intended_at_ms)),
    PRIMARY KEY (plan_id, ordinal),
    FOREIGN KEY (plan_id, ordinal) REFERENCES owned_audio_recovery_entries(plan_id, ordinal) ON DELETE RESTRICT
) STRICT;

CREATE UNIQUE INDEX owned_audio_payload_release_one_pending
ON owned_audio_payload_releases(plan_id) WHERE outcome IS NULL;

DROP TRIGGER owned_audio_removal_prevent_late_cancellation;
CREATE TRIGGER owned_audio_removal_prevent_late_cancellation
BEFORE UPDATE OF cancelled_at_ms ON owned_audio_removal_plans
WHEN NEW.cancelled_at_ms IS NOT OLD.cancelled_at_ms
    AND EXISTS (SELECT 1 FROM owned_audio_removal_intents
        WHERE plan_id = OLD.id OR (recording_id = OLD.recording_id
            AND restored_at_ms IS NULL AND released_at_ms IS NULL))
BEGIN
    SELECT RAISE(ABORT, 'audio removal intent already reserved');
END;

CREATE TRIGGER owned_audio_keep_payload_release_evidence
BEFORE UPDATE ON owned_audio_payload_releases
WHEN OLD.outcome IS NOT NULL OR NEW.plan_id IS NOT OLD.plan_id
    OR NEW.ordinal IS NOT OLD.ordinal OR NEW.original_parent IS NOT OLD.original_parent
    OR NEW.staging_parent IS NOT OLD.staging_parent OR NEW.intended_at_ms IS NOT OLD.intended_at_ms
BEGIN
    SELECT RAISE(ABORT, 'audio payload release evidence is immutable');
END;

CREATE TRIGGER owned_audio_keep_payload_release_rows
BEFORE DELETE ON owned_audio_payload_releases
BEGIN
    SELECT RAISE(ABORT, 'audio payload release evidence is immutable');
END;

CREATE TRIGGER owned_audio_keep_terminal_release
BEFORE UPDATE OF released_at_ms ON owned_audio_removal_intents
WHEN OLD.released_at_ms IS NOT NULL AND NEW.released_at_ms IS NOT OLD.released_at_ms
BEGIN
    SELECT RAISE(ABORT, 'audio payload release already recorded');
END;

CREATE TRIGGER owned_audio_release_invalidate_reviews
AFTER UPDATE OF released_at_ms ON owned_audio_removal_intents
WHEN OLD.released_at_ms IS NULL AND NEW.released_at_ms IS NOT NULL
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;
