-- Completed rematch passes and what each found for review. No voice vectors or
-- transcript text. Version 0030 is reserved for other work.
CREATE TABLE rematch_passes (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT UNIQUE NOT NULL,
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    data TEXT NOT NULL CHECK(json_valid(data))
);
CREATE INDEX rematch_passes_recording ON rematch_passes(recording_id, sequence);

-- A person is named only in the column, so removing them clears the name here.
CREATE TABLE rematch_outcomes (
    pass_id TEXT NOT NULL REFERENCES rematch_passes(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    segment_id TEXT NOT NULL,
    profile_id TEXT REFERENCES speaker_profiles(id) ON DELETE SET NULL,
    data TEXT NOT NULL CHECK(json_valid(data)),
    PRIMARY KEY (pass_id, ordinal)
);
CREATE INDEX rematch_outcomes_profile ON rematch_outcomes(profile_id)
    WHERE profile_id IS NOT NULL;

CREATE TRIGGER prepared_content_rematch_passes_insert
BEFORE INSERT ON rematch_passes
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id = NEW.recording_id)
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

-- Deleting a transcript retires what was derived from it. Deleting the whole
-- recording also cascades. There is deliberately no delete guard: this trigger
-- may run before the deletion trigger lifts its own prepared fence.
CREATE TRIGGER transcript_deletion_retire_rematch_history
AFTER UPDATE OF completed_at_ms ON transcript_deletions
WHEN OLD.completed_at_ms IS NULL AND NEW.completed_at_ms IS NOT NULL
BEGIN
    DELETE FROM rematch_passes WHERE recording_id = NEW.recording_id;
END;
