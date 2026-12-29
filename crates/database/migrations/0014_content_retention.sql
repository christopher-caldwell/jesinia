CREATE TABLE content_retention_policy (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL CHECK (typeof(revision) = 'integer' AND revision >= 0),
    data TEXT NOT NULL CHECK (json_valid(data) AND json_type(data) = 'object'),
    policy_updated_at TEXT
);

INSERT INTO content_retention_policy (id, revision, data)
VALUES (
    1,
    0,
    '{"defaults":{"audio":{"rule":"keep_indefinitely"},"transcript":{"rule":"keep_indefinitely"}},"meeting":{"audio":null,"transcript":null},"dictation":{"audio":null,"transcript":null}}'
);

CREATE TABLE content_protection (
    recording_id TEXT PRIMARY KEY REFERENCES recordings(id) ON DELETE CASCADE,
    keep_indefinitely INTEGER NOT NULL CHECK (keep_indefinitely IN (0, 1))
) WITHOUT ROWID;
