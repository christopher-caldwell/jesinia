-- Locator settlement is distinct from payload release. Keep the recording
-- reservation and all staged identities until the latter has its own receipt.
ALTER TABLE owned_audio_removal_intents
ADD COLUMN settled_at_ms INTEGER CHECK (
    settled_at_ms IS NULL OR (settled_at_ms >= intended_at_ms
        AND restoring_at_ms IS NULL AND restored_at_ms IS NULL)
);

CREATE TRIGGER owned_audio_removal_keep_settlement
BEFORE UPDATE ON owned_audio_removal_intents
WHEN OLD.settled_at_ms IS NOT NULL AND (
    NEW.settled_at_ms IS NOT OLD.settled_at_ms
    OR NEW.plan_id IS NOT OLD.plan_id OR NEW.recording_id IS NOT OLD.recording_id
    OR NEW.evidence IS NOT OLD.evidence OR NEW.reviewed_digest IS NOT OLD.reviewed_digest
    OR NEW.intended_at_ms IS NOT OLD.intended_at_ms
)
BEGIN
    SELECT RAISE(ABORT, 'audio locator settlement already recorded');
END;

CREATE TRIGGER owned_audio_prevent_settled_track_insert
BEFORE INSERT ON tracks
WHEN EXISTS (
    SELECT 1 FROM owned_audio_removal_intents
    WHERE recording_id = NEW.recording_id AND restored_at_ms IS NULL AND settled_at_ms IS NOT NULL
)
BEGIN
    SELECT RAISE(ABORT, 'recording audio intentionally removed');
END;

CREATE TRIGGER owned_audio_prevent_settled_locator_update
BEFORE UPDATE OF id, recording_id, data ON tracks
WHEN EXISTS (
    SELECT 1 FROM owned_audio_removal_intents i
    WHERE i.recording_id = OLD.recording_id AND i.restored_at_ms IS NULL AND i.settled_at_ms IS NOT NULL
        AND (NEW.id IS NOT OLD.id OR NEW.recording_id IS NOT OLD.recording_id
            OR json_extract(NEW.data, '$.path') IS NOT ''
            OR json_type(NEW.data, '$.available') IS NOT 'false'
            OR json_type(NEW.data, '$.size_bytes') IS NOT 'null'
            OR json_type(NEW.data, '$.modified_unix_ms') IS NOT 'null'
            OR json_extract(NEW.data, '$.provenance.intentional_removal_plan_id') IS NOT i.plan_id)
) OR (NEW.recording_id IS NOT OLD.recording_id AND EXISTS (
    SELECT 1 FROM owned_audio_removal_intents
    WHERE recording_id = NEW.recording_id AND restored_at_ms IS NULL AND settled_at_ms IS NOT NULL
))
BEGIN
    SELECT RAISE(ABORT, 'recording audio intentionally removed');
END;

-- Fence speech work prepared on an older read before the settlement writer.
-- Already-running work prevents settlement in the checked writer unit.
CREATE TRIGGER owned_audio_prevent_settled_speech_run
BEFORE INSERT ON runs
WHEN NEW.status = 'running' AND NEW.kind IN ('transcription', 'diarization')
    AND EXISTS (
        SELECT 1 FROM owned_audio_removal_intents
        WHERE recording_id = NEW.recording_id AND restored_at_ms IS NULL AND settled_at_ms IS NOT NULL
    )
BEGIN
    SELECT RAISE(ABORT, 'recording audio intentionally removed');
END;
