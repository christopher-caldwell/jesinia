-- Independent of recordings so intentional removal can survive deleting the recording.
-- The key is the deterministic recording UUID of a native session.
CREATE TABLE capture_recovery_exclusions (
    recording_id TEXT PRIMARY KEY NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('dismissed', 'removed'))
);
