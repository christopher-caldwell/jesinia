-- The prepared reservation continues to fence recording writes throughout
-- file erasure. The marker distinguishes an interrupted erase from a missing
-- reviewed file, and becomes the minimal terminal receipt on settlement.
CREATE TABLE transcript_deletions (
    operation_id TEXT PRIMARY KEY NOT NULL,
    review_id TEXT NOT NULL,
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE RESTRICT,
    review_revision INTEGER NOT NULL,
    library_identity TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL,
    completed_at_ms INTEGER CHECK (completed_at_ms >= started_at_ms)
) STRICT;
CREATE INDEX transcript_deletions_recording ON transcript_deletions(recording_id);

CREATE TRIGGER transcript_deletion_keep_prepared
BEFORE UPDATE OF state ON content_removal_intents
WHEN OLD.state = 'prepared' AND NEW.state = 'aborted' AND EXISTS (
    SELECT 1 FROM transcript_deletions WHERE operation_id = OLD.operation_id AND completed_at_ms IS NULL
)
BEGIN
    SELECT RAISE(ABORT, 'transcript deletion has started');
END;

CREATE TRIGGER transcript_deletion_retire_content
AFTER UPDATE OF completed_at_ms ON transcript_deletions
WHEN OLD.completed_at_ms IS NULL AND NEW.completed_at_ms IS NOT NULL
BEGIN
    -- Drop the live fence only inside the transaction doing the erasure.
    UPDATE content_removal_intents SET state = 'aborted', aborted_at_ms = NEW.completed_at_ms
    WHERE operation_id = NEW.operation_id AND state = 'prepared';
    SELECT CASE WHEN changes() <> 1 THEN RAISE(ABORT, 'transcript deletion lost its reservation') END;

    DELETE FROM transcript_members WHERE recording_id = NEW.recording_id;
    DELETE FROM transcript_candidates WHERE recording_id = NEW.recording_id;
    DELETE FROM transcript_candidate_decisions WHERE recording_id = NEW.recording_id;
    DELETE FROM corrections WHERE segment_id IN (SELECT id FROM segments WHERE recording_id = NEW.recording_id);
    DELETE FROM suggestion_resolutions WHERE suggestion_id IN (
        SELECT id FROM speaker_suggestions WHERE recording_id = NEW.recording_id);
    DELETE FROM speaker_suggestions WHERE recording_id = NEW.recording_id;
    DELETE FROM segments WHERE recording_id = NEW.recording_id;
    DELETE FROM runs WHERE recording_id = NEW.recording_id;
    UPDATE transcript_state SET revision = revision + 1, correction_sequence = 0, current_ambiguous = 0, history_ambiguous = 0
        WHERE recording_id = NEW.recording_id;
    DELETE FROM meeting_notes_revisions WHERE recording_id = NEW.recording_id;
    DELETE FROM meeting_assistance_automatic WHERE recording_id = NEW.recording_id;
    -- Keep the history row and audio entry point, but clear all delivery text.
    UPDATE dictations SET data = json_object(
        'id', id, 'recording_id', recording_id,
        'target', json('{"bundle_id":"","process_id":0,"element_token":""}'),
        'raw', '', 'enhanced', NULL, 'route', NULL,
        'status', 'transcript_deleted', 'failure', NULL,
        'created_at', json_extract(data, '$.created_at')
    ) WHERE recording_id = NEW.recording_id;
    UPDATE recordings SET
        metadata = json_object(
            'capture_mode', json_extract(metadata, '$.capture_mode'),
            'source_folder', json_extract(metadata, '$.source_folder'),
            'transcript_deleted', json('true')
        ),
        original = '{}', generated_title = NULL,
        source_title = CASE WHEN json_extract(metadata, '$.manifest.schema') = 'com.parakeet.local.capture'
            AND source_key = 'parakeet:capture:' || lower(json_extract(metadata, '$.manifest.meeting.id'))
            AND json_extract(metadata, '$.manifest.meeting.title') = source_title THEN source_title
            WHEN source_kind = 'dictation' OR json_extract(metadata, '$.capture_mode') = 'dictation'
                            THEN 'Dictation' ELSE 'Meeting' END
    WHERE id = NEW.recording_id;

    -- Retire private manifests and old exact proofs for this recording.
    DELETE FROM content_removal_intents WHERE recording_id = NEW.recording_id;
    DELETE FROM content_removal_reviews WHERE recording_id = NEW.recording_id;
END;

CREATE TRIGGER transcript_deletion_no_delivery_replay
BEFORE INSERT ON dictations
WHEN EXISTS (SELECT 1 FROM transcript_deletions
             WHERE recording_id = NEW.recording_id AND completed_at_ms IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT, 'dictation transcript was deleted');
END;
