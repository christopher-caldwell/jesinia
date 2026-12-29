CREATE TABLE owned_audio_removal_plans (
    id TEXT PRIMARY KEY NOT NULL,
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    evidence TEXT NOT NULL CHECK (json_valid(evidence)),
    digest TEXT NOT NULL CHECK (length(digest) = 64),
    cancelled_at_ms INTEGER CHECK (cancelled_at_ms >= 0)
) STRICT;

CREATE INDEX owned_audio_removal_plans_recording ON owned_audio_removal_plans(recording_id);
