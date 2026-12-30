-- Preserve committed intents and paths while making the recording reservation
-- conditional on a live operation. Terminal receipts remain immutable evidence.
DROP TRIGGER owned_audio_removal_populate_journal;
DROP TRIGGER owned_audio_removal_prevent_late_cancellation;
DROP INDEX owned_audio_recovery_one_move;
ALTER TABLE owned_audio_recovery_entries RENAME TO owned_audio_recovery_entries_0019;
ALTER TABLE owned_audio_removal_intents RENAME TO owned_audio_removal_intents_0019;

-- A live journal holds the recording and its approved review. Deletion of
-- either parent must never discard recovery paths and identities by cascade.
CREATE TABLE owned_audio_removal_intents (
    plan_id TEXT PRIMARY KEY NOT NULL REFERENCES owned_audio_removal_plans(id) ON DELETE RESTRICT,
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE RESTRICT,
    reviewed_digest TEXT NOT NULL CHECK (length(reviewed_digest) = 64),
    evidence TEXT NOT NULL CHECK (
        json_valid(evidence)
        AND json_type(evidence, '$.tracks') IS 'array'
        AND json_array_length(evidence, '$.tracks') BETWEEN 1 AND 16
    ),
    intended_at_ms INTEGER NOT NULL CHECK (intended_at_ms >= 0),
    restoring_at_ms INTEGER CHECK (restoring_at_ms >= 0),
    restored_at_ms INTEGER CHECK (restored_at_ms IS NULL OR (restoring_at_ms IS NOT NULL
        AND restored_at_ms >= restoring_at_ms))
) STRICT;

CREATE TABLE owned_audio_recovery_entries (
    plan_id TEXT NOT NULL REFERENCES owned_audio_removal_intents(plan_id) ON DELETE RESTRICT,
    ordinal INTEGER NOT NULL CHECK (ordinal BETWEEN 0 AND 15),
    track_id TEXT NOT NULL,
    staging_relative_path TEXT NOT NULL CHECK (
        staging_relative_path = '.owned-audio-recovery/' || plan_id || '/files/' || ordinal
    ),
    state TEXT NOT NULL CHECK (state IN ('pending', 'moving', 'staged', 'needs_attention')),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    PRIMARY KEY (plan_id, ordinal),
    UNIQUE (plan_id, track_id)
) STRICT;

CREATE UNIQUE INDEX owned_audio_recovery_one_move
ON owned_audio_recovery_entries(plan_id) WHERE state = 'moving';

CREATE UNIQUE INDEX owned_audio_removal_live_recording
ON owned_audio_removal_intents(recording_id) WHERE restored_at_ms IS NULL;
CREATE INDEX owned_audio_removal_live_plan
ON owned_audio_removal_intents(plan_id) WHERE restored_at_ms IS NULL;

INSERT INTO owned_audio_removal_intents
    (plan_id, recording_id, reviewed_digest, evidence, intended_at_ms)
SELECT plan_id, recording_id, reviewed_digest, evidence, intended_at_ms
FROM owned_audio_removal_intents_0019;
INSERT INTO owned_audio_recovery_entries SELECT * FROM owned_audio_recovery_entries_0019;
DROP TABLE owned_audio_recovery_entries_0019;
DROP TABLE owned_audio_removal_intents_0019;

CREATE TRIGGER owned_audio_removal_populate_journal
AFTER INSERT ON owned_audio_removal_intents
BEGIN
    INSERT INTO owned_audio_recovery_entries
        (plan_id, ordinal, track_id, staging_relative_path, state, updated_at_ms)
    SELECT NEW.plan_id, track.key, json_extract(track.value, '$.track_id'),
        '.owned-audio-recovery/' || NEW.plan_id || '/files/' || track.key, 'pending', NEW.intended_at_ms
    FROM json_each(NEW.evidence, '$.tracks') AS track;
END;

CREATE TRIGGER owned_audio_removal_prevent_late_cancellation
BEFORE UPDATE OF cancelled_at_ms ON owned_audio_removal_plans
WHEN NEW.cancelled_at_ms IS NOT OLD.cancelled_at_ms
    AND EXISTS (SELECT 1 FROM owned_audio_removal_intents WHERE recording_id = OLD.recording_id
        AND restored_at_ms IS NULL)
BEGIN
    SELECT RAISE(ABORT, 'audio removal intent already reserved');
END;

CREATE TRIGGER owned_audio_removal_keep_terminal_receipt
BEFORE UPDATE ON owned_audio_removal_intents
WHEN OLD.restored_at_ms IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'audio restoration already settled');
END;

CREATE TRIGGER owned_audio_restoration_invalidate_reviews
AFTER UPDATE OF restored_at_ms ON owned_audio_removal_intents
WHEN OLD.restored_at_ms IS NULL AND NEW.restored_at_ms IS NOT NULL
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;
