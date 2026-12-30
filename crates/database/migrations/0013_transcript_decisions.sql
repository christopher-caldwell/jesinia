-- A temporary candidate loses its slots on decision. Keep its outcome and
-- exact attempt references independently for idempotent requests and replay.
CREATE TABLE transcript_candidate_decisions (
    recording_id TEXT NOT NULL REFERENCES transcript_state(recording_id) ON DELETE CASCADE,
    candidate_id TEXT NOT NULL,
    decision TEXT NOT NULL CHECK(decision IN ('accept', 'discard')),
    expected_revision INTEGER NOT NULL CHECK(expected_revision >= 0),
    resulting_revision INTEGER NOT NULL,
    finalization_id TEXT,
    analysis_id TEXT,
    run_ids TEXT NOT NULL CHECK(json_valid(run_ids) AND json_type(run_ids) = 'array'),
    PRIMARY KEY (recording_id, candidate_id),
    CHECK(resulting_revision = expected_revision + (decision = 'accept'))
) WITHOUT ROWID;
