-- Store references only. Imported segments have no row in runs. A generated
-- source run can intentionally have no segments and still suppress the import.
CREATE UNIQUE INDEX runs_recording_id ON runs(recording_id, id);
CREATE UNIQUE INDEX segments_recording_id ON segments(recording_id, id);
CREATE INDEX runs_transcript_candidates ON runs(recording_id, kind, status);
CREATE INDEX tracks_recording ON tracks(recording_id);
CREATE INDEX segments_recording_run ON segments(recording_id, run_id);

CREATE TABLE transcript_state (
    recording_id TEXT PRIMARY KEY NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL DEFAULT 0 CHECK(revision >= 0),
    correction_sequence INTEGER NOT NULL DEFAULT 0 CHECK(correction_sequence >= 0),
    current_ambiguous INTEGER NOT NULL DEFAULT 0 CHECK(current_ambiguous IN (0, 1)),
    history_ambiguous INTEGER NOT NULL DEFAULT 0 CHECK(history_ambiguous IN (0, 1))
);

CREATE TABLE transcript_members (
    recording_id TEXT NOT NULL REFERENCES transcript_state(recording_id) ON DELETE CASCADE,
    slot TEXT NOT NULL CHECK(slot IN ('original', 'current')),
    kind TEXT NOT NULL CHECK(kind IN ('import', 'run')),
    source_id TEXT NOT NULL,
    run_id TEXT GENERATED ALWAYS AS (CASE WHEN kind = 'run' THEN source_id END) VIRTUAL,
    segment_id TEXT GENERATED ALWAYS AS (CASE WHEN kind = 'import' THEN source_id END) VIRTUAL,
    PRIMARY KEY (recording_id, slot, kind, source_id),
    FOREIGN KEY (recording_id, run_id) REFERENCES runs(recording_id, id),
    FOREIGN KEY (recording_id, segment_id) REFERENCES segments(recording_id, id)
) WITHOUT ROWID;

-- SQLite views cannot take a recording parameter. The trigger holds the
-- one-recording scope only during its statement, under the SQLite write lock.
-- CROSS JOIN fixes the index lookup order even when a view is materialized.
CREATE TABLE transcript_legacy_sync_scope (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    recording_id TEXT NOT NULL
);

-- Preserve 0006 semantics, including loose bounds, null track IDs, and peers
-- with differing declarations. The newest inserted eligible run wins per
-- track. Keep this bridge until explicit publication replaces it.
CREATE VIEW transcript_full_runs AS
SELECT r.rowid AS position, r.id, r.recording_id, r.data,
       json_extract(data, '$.configuration.track.id') AS track_id,
       json_type(data, '$.configuration.publication_group') AS group_type,
       json_extract(data, '$.configuration.publication_group.id') AS group_id,
       json_type(data, '$.configuration.publication_group.track_ids') AS group_tracks_type
FROM transcript_legacy_sync_scope scope CROSS JOIN runs r
WHERE r.recording_id = scope.recording_id AND kind = 'transcription' AND status = 'completed'
  AND coalesce(json_extract(data, '$.configuration.request.start_ms'), 0) = 0
  AND json_extract(data, '$.configuration.request.duration_ms') IS NULL;

CREATE VIEW transcript_legacy_eligible_runs AS
SELECT r.*
FROM transcript_full_runs r
WHERE r.group_type IS NULL OR r.group_type = 'null'
   OR (
       r.group_tracks_type = 'array'
       AND json_array_length(r.data, '$.configuration.publication_group.track_ids') > 0
       AND NOT EXISTS (
           SELECT 1 FROM json_each(r.data, '$.configuration.publication_group.track_ids') expected
           WHERE NOT EXISTS (
               SELECT 1 FROM transcript_full_runs peer
               WHERE peer.recording_id = r.recording_id AND peer.group_id = r.group_id
                 AND peer.track_id = expected.value
           )
       )
   );

CREATE VIEW transcript_import_members AS
SELECT s.recording_id, 'import' AS kind, s.id AS source_id
FROM transcript_legacy_sync_scope scope CROSS JOIN segments s
WHERE s.recording_id = scope.recording_id AND s.run_id = 'import:' || scope.recording_id;

CREATE VIEW transcript_legacy_current_members AS
SELECT r.recording_id, 'run' AS kind, r.id AS source_id
FROM transcript_legacy_eligible_runs r
WHERE NOT EXISTS (
    SELECT 1 FROM transcript_legacy_eligible_runs newer
    WHERE newer.recording_id = r.recording_id AND newer.track_id IS r.track_id
      AND newer.position > r.position
)
UNION ALL
SELECT s.recording_id, s.kind, s.source_id
FROM transcript_import_members s
WHERE NOT EXISTS (SELECT 1 FROM transcript_legacy_eligible_runs r WHERE r.recording_id = s.recording_id);

-- Historical availability can change. Require coverage of all recorded source
-- identities (including unavailable ones), excluding playback derivatives.
CREATE VIEW transcript_source_tracks AS
SELECT t.recording_id, t.id, json_extract(t.data, '$.kind') AS kind
FROM transcript_legacy_sync_scope scope CROSS JOIN tracks t
WHERE t.recording_id = scope.recording_id AND json_extract(t.data, '$.kind') IS NOT 'playback';

-- A whole result is either one ungrouped source on a single-source recording,
-- or a batch whose members all declare the same complete source inventory.
-- Require explicit full-source bounds and usable raw text on every source.
CREATE VIEW transcript_cohort_runs AS
SELECT r.*,
       (r.group_type IS NOT NULL AND r.group_type <> 'null') AS grouped,
       CASE WHEN r.group_type IS NULL OR r.group_type = 'null' THEN r.id ELSE r.group_id END AS cohort_id,
       julianday(json_extract(r.data, '$.completed_at')) AS completed,
       (
           json_type(r.data, '$.configuration.request.start_ms') IS 'integer'
           AND json_type(r.data, '$.configuration.request.duration_ms') IS 'null'
           AND json_extract(r.data, '$.configuration.cancellation_requested_at') IS NULL
           AND nullif(trim(json_extract(r.data, '$.model')), '') IS NOT NULL
           AND nullif(trim(json_extract(r.data, '$.model_revision')), '') IS NOT NULL
           AND NOT EXISTS (
               SELECT 1 FROM recordings rec,
                   json_each(rec.metadata, '$.meeting_finalization.track_ids') expected
               WHERE rec.id = r.recording_id
                 AND json_type(rec.metadata, '$.meeting_finalization.track_ids') = 'array'
                 AND NOT EXISTS (
                     SELECT 1 FROM transcript_source_tracks t
                     WHERE t.recording_id = r.recording_id AND t.id = expected.value
                 )
           )
           AND json_type(r.data, '$.configuration.track.id') IS 'text'
           AND EXISTS (
               SELECT 1 FROM transcript_source_tracks t
               WHERE t.recording_id = r.recording_id AND t.id = r.track_id
                 AND t.kind IN ('microphone', 'system', 'file')
           )
           AND (
               (r.group_type IS NULL OR r.group_type = 'null')
               OR (
                   r.group_type = 'object'
                   AND json_type(r.data, '$.configuration.publication_group.id') IS 'text'
                   AND r.group_id <> ''
                   AND json_type(r.data, '$.configuration.publication_group.track_ids') IS 'array'
                   AND json_array_length(r.data, '$.configuration.publication_group.track_ids') = (
                       SELECT count(*) FROM transcript_source_tracks t WHERE t.recording_id = r.recording_id
                   )
                   AND NOT EXISTS (
                       SELECT 1 FROM transcript_source_tracks t
                       WHERE t.recording_id = r.recording_id AND NOT EXISTS (
                           SELECT 1 FROM json_each(r.data, '$.configuration.publication_group.track_ids') expected WHERE expected.value = t.id
                       )
                   )
               )
           )
           AND EXISTS (
               SELECT 1 FROM segments s
               WHERE s.recording_id = r.recording_id AND s.run_id = r.id
                 AND json_type(s.data, '$.text') = 'text'
                 -- Unicode White_Space, matching the raw-text trim in Rust.
                 AND trim(json_extract(s.data, '$.text'), char(
                     9, 10, 11, 12, 13, 32, 133, 160, 5760, 8192, 8193, 8194, 8195, 8196,
                     8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288
                 )) <> ''
           )
           AND NOT EXISTS (
               SELECT 1 FROM segments s
               WHERE s.recording_id = r.recording_id AND s.run_id = r.id
                 AND json_extract(s.data, '$.track_id') IS NOT r.track_id
           )
       ) AS usable
FROM transcript_full_runs r;

CREATE VIEW transcript_complete_cohorts AS
SELECT recording_id, grouped, cohort_id,
       CASE WHEN count(completed) = count(*) THEN max(completed) END AS completed
FROM transcript_cohort_runs candidate
GROUP BY recording_id, grouped, cohort_id
HAVING count(*) = count(CASE WHEN usable THEN 1 END)
   AND count(*) = count(DISTINCT track_id)
   AND count(*) = (SELECT count(*) FROM transcript_source_tracks t WHERE t.recording_id = candidate.recording_id)
   AND count(DISTINCT json_extract(data, '$.model')) = 1
   AND count(DISTINCT json_extract(data, '$.model_revision')) = 1;

-- Completion is the latest member completion. An unorderable cohort or a
-- tie at the earliest time leaves Original unset unless there is an import.
CREATE VIEW transcript_first_cohort AS
SELECT c.*
FROM transcript_complete_cohorts c
WHERE c.completed IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM transcript_complete_cohorts other
    WHERE other.recording_id = c.recording_id
      AND (other.grouped <> c.grouped OR other.cohort_id <> c.cohort_id)
      AND (other.completed IS NULL OR other.completed <= c.completed)
);

CREATE VIEW transcript_original_candidates AS
SELECT recording_id, kind, source_id FROM transcript_import_members
UNION ALL
SELECT r.recording_id, 'run', r.id
FROM transcript_first_cohort c JOIN transcript_cohort_runs r
    ON r.recording_id = c.recording_id AND r.grouped = c.grouped AND r.cohort_id = c.cohort_id
WHERE NOT EXISTS (SELECT 1 FROM transcript_import_members s WHERE s.recording_id = c.recording_id);

CREATE VIEW transcript_legacy_ambiguity AS
SELECT scope.recording_id,
       EXISTS (
           SELECT 1 FROM transcript_legacy_current_members m
           WHERE m.recording_id = scope.recording_id AND m.kind = 'run'
             -- A selected run outside any complete cohort, or a mix of cohorts.
             AND NOT EXISTS (
                 SELECT 1 FROM transcript_cohort_runs r JOIN transcript_complete_cohorts c
                   ON c.recording_id = r.recording_id AND c.grouped = r.grouped AND c.cohort_id = r.cohort_id
                 WHERE r.recording_id = m.recording_id AND r.id = m.source_id
                   AND NOT EXISTS (
                       SELECT 1 FROM transcript_legacy_current_members other
                       JOIN transcript_cohort_runs p ON p.recording_id = other.recording_id AND p.id = other.source_id
                       WHERE other.recording_id = r.recording_id AND other.kind = 'run'
                         AND (p.grouped IS NOT r.grouped OR p.cohort_id IS NOT r.cohort_id)
                   )
             )
       ) AS current_ambiguous,
       (
           EXISTS (
               SELECT 1 FROM transcript_legacy_eligible_runs r
               WHERE r.recording_id = scope.recording_id AND NOT EXISTS (
                   SELECT 1 FROM transcript_cohort_runs p JOIN transcript_complete_cohorts c
                     ON c.recording_id = p.recording_id AND c.grouped = p.grouped AND c.cohort_id = p.cohort_id
                   WHERE p.recording_id = r.recording_id AND p.id = r.id
               )
           )
           OR (
               EXISTS (SELECT 1 FROM transcript_complete_cohorts c WHERE c.recording_id = scope.recording_id)
               AND NOT EXISTS (SELECT 1 FROM transcript_first_cohort c WHERE c.recording_id = scope.recording_id)
               AND NOT EXISTS (SELECT 1 FROM transcript_import_members s WHERE s.recording_id = scope.recording_id)
           )
       ) AS history_ambiguous
FROM transcript_legacy_sync_scope scope;

-- The adapter calls this once after all segment rows have been written, in
-- the import/settlement transaction. Baselines start at revision zero.
CREATE VIEW sync_legacy_transcript AS
SELECT recording_id, 0 AS baseline FROM transcript_state WHERE 0;

CREATE TRIGGER sync_legacy_transcript_membership
INSTEAD OF INSERT ON sync_legacy_transcript
BEGIN
    INSERT INTO transcript_legacy_sync_scope(singleton, recording_id) VALUES (1, NEW.recording_id);

    INSERT INTO transcript_state(recording_id, correction_sequence)
    SELECT NEW.recording_id, coalesce(max(c.sequence), 0)
    FROM corrections c JOIN segments s ON s.id = c.segment_id
    WHERE s.recording_id = NEW.recording_id
    ON CONFLICT(recording_id) DO NOTHING;

    UPDATE transcript_state
    SET revision = revision + (NEW.baseline = 0 AND (
            EXISTS (
                SELECT kind, source_id FROM transcript_legacy_current_members WHERE recording_id = NEW.recording_id
                EXCEPT
                SELECT kind, source_id FROM transcript_members WHERE recording_id = NEW.recording_id AND slot = 'current'
            )
            OR EXISTS (
                SELECT kind, source_id FROM transcript_members WHERE recording_id = NEW.recording_id AND slot = 'current'
                EXCEPT
                SELECT kind, source_id FROM transcript_legacy_current_members WHERE recording_id = NEW.recording_id
            )
            OR (
                NOT EXISTS (SELECT 1 FROM transcript_members WHERE recording_id = NEW.recording_id AND slot = 'original')
                AND EXISTS (SELECT 1 FROM transcript_original_candidates WHERE recording_id = NEW.recording_id)
            )
            OR transcript_state.current_ambiguous <> flags.current_ambiguous
            OR transcript_state.history_ambiguous < flags.history_ambiguous
        )),
        current_ambiguous = flags.current_ambiguous,
        history_ambiguous = max(transcript_state.history_ambiguous, flags.history_ambiguous, flags.current_ambiguous)
    FROM transcript_legacy_ambiguity flags
    WHERE transcript_state.recording_id = NEW.recording_id AND flags.recording_id = NEW.recording_id;

    INSERT INTO transcript_members(recording_id, slot, kind, source_id)
    SELECT recording_id, 'original', kind, source_id
    FROM transcript_original_candidates
    WHERE recording_id = NEW.recording_id AND NOT EXISTS (
        SELECT 1 FROM transcript_members WHERE recording_id = NEW.recording_id AND slot = 'original'
    );

    DELETE FROM transcript_members
    WHERE recording_id = NEW.recording_id AND slot = 'current'
      AND (kind, source_id) NOT IN (
          SELECT kind, source_id FROM transcript_legacy_current_members WHERE recording_id = NEW.recording_id
      );

    INSERT INTO transcript_members(recording_id, slot, kind, source_id)
    SELECT recording_id, 'current', kind, source_id
    FROM transcript_legacy_current_members WHERE recording_id = NEW.recording_id
    ON CONFLICT(recording_id, slot, kind, source_id) DO NOTHING;

    DELETE FROM transcript_legacy_sync_scope WHERE singleton = 1;
END;

INSERT INTO sync_legacy_transcript(recording_id, baseline) SELECT id, 1 FROM recordings;

-- Corrections keep their existing append sequence and exact segment identity.
-- Include edits on retained non-current evidence and profile deletion (SET
-- NULL), which can change the effective identity without an appended row.
CREATE TRIGGER transcript_correction_append
AFTER INSERT ON corrections
BEGIN
    UPDATE transcript_state SET revision = revision + 1,
        correction_sequence = max(correction_sequence, NEW.sequence)
    WHERE recording_id = (SELECT recording_id FROM segments WHERE id = NEW.segment_id);
END;

CREATE TRIGGER transcript_correction_profile_change
AFTER UPDATE OF profile_id ON corrections
WHEN OLD.profile_id IS NOT NEW.profile_id
BEGIN
    UPDATE transcript_state SET revision = revision + 1
    WHERE recording_id = (SELECT recording_id FROM segments WHERE id = NEW.segment_id);
END;

-- The normal start writes a running row. Preserve the adapter's existing
-- ability to insert an already-completed run with no segment payload.
CREATE TRIGGER transcript_completed_run_insert
AFTER INSERT ON runs
WHEN NEW.kind = 'transcription' AND NEW.status = 'completed'
BEGIN
    INSERT INTO sync_legacy_transcript(recording_id, baseline) VALUES (NEW.recording_id, 0);
END;
