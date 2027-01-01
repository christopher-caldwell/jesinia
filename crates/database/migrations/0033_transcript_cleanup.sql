-- AI transcript cleanup versions over Current, plus explicit cleanup consent.
-- Original and manual corrections remain untouched; versions carry only cleaned text.
CREATE TABLE transcript_cleanup_versions (
    sequence INTEGER PRIMARY KEY,
    id TEXT UNIQUE NOT NULL,
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    data TEXT NOT NULL CHECK(json_valid(data))
);
CREATE INDEX transcript_cleanup_versions_recording
    ON transcript_cleanup_versions(recording_id, sequence);

CREATE TABLE transcript_cleanup_preferences (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    revision INTEGER NOT NULL CHECK(revision >= 1),
    data TEXT NOT NULL CHECK(json_valid(data))
);

-- Match 0016 preview invalidation: any version change invalidates bounded previews.
CREATE TRIGGER content_evidence_transcript_cleanup_versions_insert
AFTER INSERT ON transcript_cleanup_versions
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_cleanup_versions_update
AFTER UPDATE OF recording_id, data ON transcript_cleanup_versions
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

CREATE TRIGGER content_evidence_transcript_cleanup_versions_delete
AFTER DELETE ON transcript_cleanup_versions
BEGIN
    UPDATE content_retention_policy SET evidence_revision = evidence_revision + 1 WHERE id = 1;
END;

-- A prepared content removal freezes cleanup versions like notes revisions.
CREATE TRIGGER prepared_content_transcript_cleanup_versions_insert
BEFORE INSERT ON transcript_cleanup_versions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_cleanup_versions_update
BEFORE UPDATE ON transcript_cleanup_versions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_cleanup_versions_delete
BEFORE DELETE ON transcript_cleanup_versions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

-- Retire every cleanup version with its transcript or whole recording.
DROP TRIGGER transcript_deletion_retire_content;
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
    DELETE FROM transcript_cleanup_versions WHERE recording_id = NEW.recording_id;
    DELETE FROM meeting_assistance_automatic WHERE recording_id = NEW.recording_id;
    -- Keep the history row and audio entry point, but clear all delivery text.
    UPDATE dictations SET data = json_object(
        'id', id, 'recording_id', recording_id,
        'target', json('{"bundle_id":"","process_id":0,"element_token":""}'),
        'raw', '', 'enhanced', NULL, 'route', NULL,
        'status', 'transcript_deleted', 'failure', NULL,
        'created_at', json_extract(data, '$.created_at')
    ) WHERE recording_id = NEW.recording_id AND NEW.scope = 'transcript_only';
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
    WHERE id = NEW.recording_id AND NEW.scope = 'transcript_only';

    -- Retire private manifests and old exact proofs for this recording.
    DELETE FROM content_removal_intents WHERE recording_id = NEW.recording_id;
    DELETE FROM content_removal_reviews WHERE recording_id = NEW.recording_id;
    -- Retire child evidence while the original recording and owners still
    -- exist. Any live audio reservation would violate the reviewed scope.
    SELECT CASE WHEN NEW.scope = 'whole_recording' AND EXISTS (
        SELECT 1 FROM owned_audio_removal_intents WHERE recording_id = NEW.recording_id
          AND restored_at_ms IS NULL AND released_at_ms IS NULL
    ) THEN RAISE(ABORT, 'live audio recovery cannot be retired') END;
    DELETE FROM owned_audio_payload_releases WHERE NEW.scope = 'whole_recording' AND plan_id IN (
        SELECT plan_id FROM owned_audio_removal_intents WHERE recording_id = NEW.recording_id);
    DELETE FROM owned_audio_recovery_entries WHERE NEW.scope = 'whole_recording' AND plan_id IN (
        SELECT plan_id FROM owned_audio_removal_intents WHERE recording_id = NEW.recording_id);
    DELETE FROM owned_audio_removal_intents WHERE NEW.scope = 'whole_recording' AND recording_id = NEW.recording_id;
    DELETE FROM owned_audio_removal_plans WHERE NEW.scope = 'whole_recording' AND recording_id = NEW.recording_id;
    DELETE FROM dictations WHERE NEW.scope = 'whole_recording' AND recording_id = NEW.recording_id;
    DELETE FROM transcript_deletions WHERE NEW.scope = 'whole_recording' AND recording_id = NEW.recording_id
        AND operation_id <> NEW.operation_id;
    INSERT INTO capture_recovery_exclusions(recording_id, state)
    SELECT NEW.recording_id, 'removed' WHERE NEW.scope = 'whole_recording'
    ON CONFLICT(recording_id) DO UPDATE SET state = 'removed';
    DELETE FROM recordings WHERE NEW.scope = 'whole_recording' AND id = NEW.recording_id;

END;
