-- Durable queue of reviewed speaker decisions. Rows retain only the exact
-- reviewed target identities and freshness needed to recheck and execute later,
-- never a transcript copy, selected audio or voice vectors.
CREATE TABLE speaker_decision_queue (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    dedupe_key TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('individual', 'selected_group', 'suggestion')),
    status TEXT NOT NULL DEFAULT 'queued'
        CHECK(status IN ('queued', 'claimed', 'settled', 'cancelled')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
    claim_owner TEXT,
    claim_token TEXT,
    claimed_at TEXT,
    claim_expires_at TEXT,
    cancelled_at TEXT,
    settled_at TEXT,
    outcome TEXT CHECK(outcome IS NULL OR json_valid(outcome)),
    data TEXT NOT NULL CHECK(json_valid(data)),
    CHECK (
        (
            claim_owner IS NULL
            AND claim_token IS NULL
            AND claimed_at IS NULL
            AND claim_expires_at IS NULL
        )
        OR (
            status = 'claimed'
            AND claim_owner IS NOT NULL
            AND claim_token IS NOT NULL
            AND claimed_at IS NOT NULL
            AND claim_expires_at IS NOT NULL
            AND claim_expires_at > claimed_at
        )
    ),
    CHECK ((status = 'claimed') = (claim_token IS NOT NULL)),
    CHECK ((status = 'cancelled') = (cancelled_at IS NOT NULL)),
    CHECK ((status = 'settled') = (settled_at IS NOT NULL AND outcome IS NOT NULL)),
    CHECK (status = 'settled' OR outcome IS NULL),
    CHECK (status <> 'cancelled' OR settled_at IS NULL),
    CHECK (status <> 'settled' OR cancelled_at IS NULL)
) STRICT;

-- One active queue entry per exact reviewed decision; retries dedupe to it.
CREATE UNIQUE INDEX speaker_decision_queue_active_dedupe
    ON speaker_decision_queue(recording_id, dedupe_key)
    WHERE status IN ('queued', 'claimed');

CREATE INDEX speaker_decision_queue_queued
    ON speaker_decision_queue(sequence)
    WHERE status = 'queued';

CREATE INDEX speaker_decision_queue_recording
    ON speaker_decision_queue(recording_id, sequence);

-- A recording with a prepared content removal cannot accept new queued work.
CREATE TRIGGER prepared_content_speaker_decision_queue_insert
BEFORE INSERT ON speaker_decision_queue
WHEN EXISTS (
    SELECT 1 FROM content_removal_intents
    WHERE state = 'prepared' AND recording_id = NEW.recording_id
)
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

-- Transcript-only deletion retires every pending decision for that recording.
-- Whole-recording deletion also removes these rows by the recording cascade.
CREATE TRIGGER transcript_deletion_retire_speaker_decision_queue
AFTER UPDATE OF completed_at_ms ON transcript_deletions
WHEN OLD.completed_at_ms IS NULL AND NEW.completed_at_ms IS NOT NULL
BEGIN
    DELETE FROM speaker_decision_queue WHERE recording_id = NEW.recording_id;
END;
