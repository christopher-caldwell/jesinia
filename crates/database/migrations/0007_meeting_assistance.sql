ALTER TABLE recordings ADD COLUMN generated_title TEXT;

CREATE TABLE meeting_assistance_preferences (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    data TEXT NOT NULL CHECK (json_valid(data))
);

CREATE TABLE meeting_notes_templates (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    data TEXT NOT NULL CHECK (json_valid(data))
);
CREATE TABLE meeting_notes_revisions (
    sequence INTEGER PRIMARY KEY,
    id TEXT UNIQUE NOT NULL,
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    data TEXT NOT NULL CHECK (json_valid(data))
);
CREATE INDEX meeting_notes_revisions_recording ON meeting_notes_revisions(recording_id, sequence);

CREATE TABLE meeting_assistance_automatic (
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    finalization_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('title','notes')),
    started_at TEXT NOT NULL,
    outcome TEXT,
    PRIMARY KEY (recording_id, finalization_id, kind)
);
