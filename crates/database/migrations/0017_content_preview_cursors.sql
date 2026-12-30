-- Provision once through explicit migration. Preview only reads this key.
CREATE TABLE content_preview_cursor_key (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    signing_key BLOB NOT NULL CHECK (typeof(signing_key) = 'blob' AND length(signing_key) = 32)
);

INSERT INTO content_preview_cursor_key (id, signing_key) VALUES (1, randomblob(32));
