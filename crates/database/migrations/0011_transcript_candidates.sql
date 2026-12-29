CREATE TABLE transcript_candidates (
    recording_id TEXT PRIMARY KEY NOT NULL REFERENCES transcript_state(recording_id) ON DELETE CASCADE,
    id TEXT NOT NULL UNIQUE,
    base_revision INTEGER NOT NULL CHECK(base_revision >= 0),
    model TEXT NOT NULL,
    model_revision TEXT NOT NULL,
    whole_recording INTEGER NOT NULL CHECK(whole_recording IN (0, 1))
);

CREATE UNIQUE INDEX transcript_candidates_recording_id ON transcript_candidates(recording_id, id);

CREATE TABLE transcript_candidate_sources (
    recording_id TEXT NOT NULL,
    candidate_id TEXT NOT NULL,
    track_id TEXT NOT NULL,
    run_id TEXT UNIQUE,
    usable_full_source INTEGER NOT NULL DEFAULT 0 CHECK(usable_full_source IN (0, 1)),
    PRIMARY KEY (candidate_id, track_id),
    FOREIGN KEY (recording_id, candidate_id) REFERENCES transcript_candidates(recording_id, id) ON DELETE CASCADE,
    FOREIGN KEY (recording_id, run_id) REFERENCES runs(recording_id, id)
) WITHOUT ROWID;

-- Marked attempts stay out of compatibility selection even after discard or
-- retry. Only an explicitly initialized Original can contribute its already
-- published source runs if an unmarked workflow subsequently invokes the bridge.
DROP VIEW transcript_full_runs;
CREATE VIEW transcript_full_runs AS
SELECT r.rowid AS position, r.id, r.recording_id, r.data,
       json_extract(r.data, '$.configuration.track.id') AS track_id,
       json_type(r.data, '$.configuration.publication_group') AS group_type,
       json_extract(r.data, '$.configuration.publication_group.id') AS group_id,
       json_type(r.data, '$.configuration.publication_group.track_ids') AS group_tracks_type
FROM transcript_legacy_sync_scope scope CROSS JOIN runs r
WHERE r.recording_id = scope.recording_id AND kind = 'transcription' AND status = 'completed'
  AND coalesce(json_extract(r.data, '$.configuration.request.start_ms'), 0) = 0
  AND json_extract(r.data, '$.configuration.request.duration_ms') IS NULL
  AND (
      json_extract(r.data, '$.configuration.transcript_candidate') IS NULL
      OR EXISTS (
          SELECT 1 FROM transcript_members m
          WHERE m.recording_id = r.recording_id AND m.slot = 'original'
            AND m.kind = 'run' AND m.source_id = r.id
      )
  );

DROP TRIGGER transcript_completed_run_insert;
CREATE TRIGGER transcript_completed_run_insert
AFTER INSERT ON runs
WHEN NEW.kind = 'transcription' AND NEW.status = 'completed'
 AND json_extract(NEW.data, '$.configuration.transcript_candidate') IS NULL
BEGIN
    INSERT INTO sync_legacy_transcript(recording_id, baseline) VALUES (NEW.recording_id, 0);
END;
