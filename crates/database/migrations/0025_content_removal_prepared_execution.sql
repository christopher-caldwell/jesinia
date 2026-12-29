-- Preserve 0024 authorizations while extending the checked lifecycle.
DROP TRIGGER content_removal_authorized_review_only;
DROP TRIGGER audio_removal_respects_content_reservation;
DROP TRIGGER audio_removal_update_respects_content_reservation;
DROP TRIGGER content_removal_intent_withdraw_only;
DROP TRIGGER content_removal_keep_pending_intent;
DROP TRIGGER content_review_respects_pending_intent;

CREATE TABLE content_removal_intents_v25 (
    operation_id TEXT PRIMARY KEY NOT NULL CHECK (length(operation_id) = 36 AND operation_id <> review_id),
    review_id TEXT NOT NULL REFERENCES content_removal_reviews(id) ON DELETE RESTRICT,
    recording_id TEXT NOT NULL REFERENCES recordings(id) ON DELETE RESTRICT,
    review_revision INTEGER NOT NULL CHECK (review_revision >= 0),
    format_version INTEGER NOT NULL,
    reviewed_digest BLOB NOT NULL CHECK (length(reviewed_digest) = 32),
    authorized_at_ms INTEGER NOT NULL CHECK (authorized_at_ms >= 0),
    state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'withdrawn', 'prepared', 'aborted')),
    withdrawn_at_ms INTEGER,
    prepared_at_ms INTEGER,
    aborted_at_ms INTEGER,
    CHECK (
        (state = 'pending' AND withdrawn_at_ms IS NULL AND prepared_at_ms IS NULL AND aborted_at_ms IS NULL)
        OR (state = 'withdrawn' AND withdrawn_at_ms IS NOT NULL AND withdrawn_at_ms >= authorized_at_ms
            AND prepared_at_ms IS NULL AND aborted_at_ms IS NULL)
        OR (state = 'prepared' AND withdrawn_at_ms IS NULL AND prepared_at_ms IS NOT NULL
            AND prepared_at_ms >= authorized_at_ms AND aborted_at_ms IS NULL)
        OR (state = 'aborted' AND withdrawn_at_ms IS NULL AND prepared_at_ms IS NOT NULL
            AND prepared_at_ms >= authorized_at_ms AND aborted_at_ms IS NOT NULL AND aborted_at_ms >= prepared_at_ms)
    ),
    FOREIGN KEY (review_id, format_version, reviewed_digest)
        REFERENCES content_removal_review_evidence(review_id, format_version, digest) ON DELETE RESTRICT
) STRICT;

INSERT INTO content_removal_intents_v25 (
    operation_id, review_id, recording_id, review_revision, format_version, reviewed_digest,
    authorized_at_ms, state, withdrawn_at_ms
)
SELECT operation_id, review_id, recording_id, review_revision, format_version, reviewed_digest,
       authorized_at_ms, state, withdrawn_at_ms
FROM content_removal_intents;
DROP TABLE content_removal_intents;
ALTER TABLE content_removal_intents_v25 RENAME TO content_removal_intents;

CREATE UNIQUE INDEX content_removal_one_active_recording
ON content_removal_intents(recording_id) WHERE state IN ('pending', 'prepared');
CREATE UNIQUE INDEX content_removal_prepared_recording
ON content_removal_intents(recording_id) WHERE state = 'prepared';
CREATE INDEX content_removal_prepared_operations
ON content_removal_intents(operation_id) WHERE state = 'prepared';
CREATE INDEX content_removal_pending_operations
ON content_removal_intents(operation_id) WHERE state = 'pending';
CREATE INDEX content_removal_intents_review
ON content_removal_intents(review_id, state);

-- The two protocols share SQLite's serialized writer. These checks also cover
-- direct writes and old audio writers that do not query the new reservation.
CREATE TRIGGER content_removal_authorized_review_only
BEFORE INSERT ON content_removal_intents
WHEN NEW.state <> 'pending'
    OR NOT EXISTS (
        SELECT 1 FROM content_removal_reviews r WHERE r.id = NEW.review_id
            AND r.recording_id = NEW.recording_id AND r.cancelled_at_ms IS NULL
            AND r.revision = NEW.review_revision AND r.created_at_ms <= NEW.authorized_at_ms
    )
    OR EXISTS (
        SELECT 1 FROM owned_audio_removal_intents a WHERE a.recording_id = NEW.recording_id
            AND a.restored_at_ms IS NULL AND a.released_at_ms IS NULL
    )
BEGIN
    SELECT RAISE(ABORT, 'content removal reservation conflicts with review or audio intent');
END;

CREATE TRIGGER audio_removal_respects_content_reservation
BEFORE INSERT ON owned_audio_removal_intents
WHEN NEW.restored_at_ms IS NULL AND NEW.released_at_ms IS NULL AND EXISTS (
    SELECT 1 FROM content_removal_intents i WHERE i.recording_id = NEW.recording_id
        AND i.state IN ('pending', 'prepared')
)
BEGIN
    SELECT RAISE(ABORT, 'recording has a pending content removal intent');
END;

CREATE TRIGGER audio_removal_update_respects_content_reservation
BEFORE UPDATE OF recording_id, restored_at_ms, released_at_ms ON owned_audio_removal_intents
WHEN NEW.restored_at_ms IS NULL AND NEW.released_at_ms IS NULL AND EXISTS (
    SELECT 1 FROM content_removal_intents i WHERE i.recording_id = NEW.recording_id
        AND i.state IN ('pending', 'prepared')
)
BEGIN
    SELECT RAISE(ABORT, 'recording has a pending content removal intent');
END;

CREATE TRIGGER content_removal_intent_transition_only
BEFORE UPDATE ON content_removal_intents
WHEN NOT (
    (OLD.state = 'pending' AND NEW.state IN ('withdrawn', 'prepared'))
    OR (OLD.state = 'prepared' AND NEW.state = 'aborted' AND NEW.prepared_at_ms IS OLD.prepared_at_ms)
)
    OR NEW.operation_id IS NOT OLD.operation_id OR NEW.review_id IS NOT OLD.review_id
    OR NEW.recording_id IS NOT OLD.recording_id OR NEW.review_revision IS NOT OLD.review_revision
    OR NEW.format_version IS NOT OLD.format_version OR NEW.reviewed_digest IS NOT OLD.reviewed_digest
    OR NEW.authorized_at_ms IS NOT OLD.authorized_at_ms
BEGIN
    SELECT RAISE(ABORT, 'content removal authorization is immutable');
END;

CREATE TRIGGER content_removal_keep_active_intent
BEFORE DELETE ON content_removal_intents
WHEN OLD.state IN ('pending', 'prepared')
BEGIN
    SELECT RAISE(ABORT, 'active content removal intent requires withdrawal or abort');
END;

CREATE TRIGGER content_review_respects_pending_intent
BEFORE UPDATE OF cancelled_at_ms ON content_removal_reviews
WHEN NEW.cancelled_at_ms IS NOT OLD.cancelled_at_ms AND EXISTS (
    SELECT 1 FROM content_removal_intents i WHERE i.review_id = OLD.id AND i.state IN ('pending', 'prepared')
)
BEGIN
    SELECT RAISE(ABORT, 'content review has a pending intent');
END;


-- Start cannot race a newly committed speech run or automatic claim. These
-- checks are repeated by the production review under the same SQLite writer.
CREATE TRIGGER content_removal_prepare_requires_idle
BEFORE UPDATE OF state ON content_removal_intents
WHEN NEW.state = 'prepared' AND (
    EXISTS (SELECT 1 FROM runs WHERE recording_id = NEW.recording_id AND status = 'running')
    OR EXISTS (SELECT 1 FROM meeting_assistance_automatic
               WHERE recording_id = NEW.recording_id AND outcome IS NULL)
)
BEGIN
    SELECT RAISE(ABORT, 'recording has unfinished work');
END;

-- A prepared execution freezes recording-owned writes, including late
-- callbacks, legacy predicates and foreign-key cascades. Pending receipts
-- deliberately do not participate. Both sides of a moved row are checked.

CREATE TRIGGER prepared_content_recordings_insert
BEFORE INSERT ON recordings
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_recordings_update
BEFORE UPDATE ON recordings
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.id, NEW.id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_recordings_delete
BEFORE DELETE ON recordings
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_tracks_insert
BEFORE INSERT ON tracks
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_tracks_update
BEFORE UPDATE ON tracks
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_tracks_delete
BEFORE DELETE ON tracks
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_runs_insert
BEFORE INSERT ON runs
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_runs_update
BEFORE UPDATE ON runs
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_runs_delete
BEFORE DELETE ON runs
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_segments_insert
BEFORE INSERT ON segments
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_segments_update
BEFORE UPDATE ON segments
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_segments_delete
BEFORE DELETE ON segments
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_state_insert
BEFORE INSERT ON transcript_state
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_state_update
BEFORE UPDATE ON transcript_state
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_state_delete
BEFORE DELETE ON transcript_state
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_members_insert
BEFORE INSERT ON transcript_members
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_members_update
BEFORE UPDATE ON transcript_members
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_members_delete
BEFORE DELETE ON transcript_members
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_candidates_insert
BEFORE INSERT ON transcript_candidates
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_candidates_update
BEFORE UPDATE ON transcript_candidates
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_candidates_delete
BEFORE DELETE ON transcript_candidates
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_candidate_sources_insert
BEFORE INSERT ON transcript_candidate_sources
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_candidate_sources_update
BEFORE UPDATE ON transcript_candidate_sources
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_candidate_sources_delete
BEFORE DELETE ON transcript_candidate_sources
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_candidate_decisions_insert
BEFORE INSERT ON transcript_candidate_decisions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_candidate_decisions_update
BEFORE UPDATE ON transcript_candidate_decisions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_transcript_candidate_decisions_delete
BEFORE DELETE ON transcript_candidate_decisions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_speaker_suggestions_insert
BEFORE INSERT ON speaker_suggestions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_speaker_suggestions_update
BEFORE UPDATE ON speaker_suggestions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_speaker_suggestions_delete
BEFORE DELETE ON speaker_suggestions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_meeting_notes_revisions_insert
BEFORE INSERT ON meeting_notes_revisions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_meeting_notes_revisions_update
BEFORE UPDATE ON meeting_notes_revisions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_meeting_notes_revisions_delete
BEFORE DELETE ON meeting_notes_revisions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_meeting_assistance_automatic_insert
BEFORE INSERT ON meeting_assistance_automatic
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_meeting_assistance_automatic_update
BEFORE UPDATE ON meeting_assistance_automatic
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_meeting_assistance_automatic_delete
BEFORE DELETE ON meeting_assistance_automatic
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_dictations_insert
BEFORE INSERT ON dictations
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_dictations_update
BEFORE UPDATE ON dictations
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_dictations_delete
BEFORE DELETE ON dictations
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_content_protection_insert
BEFORE INSERT ON content_protection
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_content_protection_update
BEFORE UPDATE ON content_protection
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_content_protection_delete
BEFORE DELETE ON content_protection
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_capture_recovery_exclusions_insert
BEFORE INSERT ON capture_recovery_exclusions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_capture_recovery_exclusions_update
BEFORE UPDATE ON capture_recovery_exclusions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_capture_recovery_exclusions_delete
BEFORE DELETE ON capture_recovery_exclusions
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_removal_plans_insert
BEFORE INSERT ON owned_audio_removal_plans
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_removal_plans_update
BEFORE UPDATE ON owned_audio_removal_plans
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_removal_plans_delete
BEFORE DELETE ON owned_audio_removal_plans
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_removal_intents_insert
BEFORE INSERT ON owned_audio_removal_intents
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_removal_intents_update
BEFORE UPDATE ON owned_audio_removal_intents
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id, NEW.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_removal_intents_delete
BEFORE DELETE ON owned_audio_removal_intents
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (OLD.recording_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;


-- Child writes inherit their recording from the indexed parent relationship.

CREATE TRIGGER prepared_content_corrections_insert
BEFORE INSERT ON corrections
WHEN EXISTS (SELECT 1 FROM segments parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.id IN (NEW.segment_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_corrections_update
BEFORE UPDATE ON corrections
WHEN EXISTS (SELECT 1 FROM segments parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.id IN (OLD.segment_id, NEW.segment_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_corrections_delete
BEFORE DELETE ON corrections
WHEN EXISTS (SELECT 1 FROM segments parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.id IN (OLD.segment_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_suggestion_resolutions_insert
BEFORE INSERT ON suggestion_resolutions
WHEN EXISTS (SELECT 1 FROM speaker_suggestions parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.id IN (NEW.suggestion_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_suggestion_resolutions_update
BEFORE UPDATE ON suggestion_resolutions
WHEN EXISTS (SELECT 1 FROM speaker_suggestions parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.id IN (OLD.suggestion_id, NEW.suggestion_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_suggestion_resolutions_delete
BEFORE DELETE ON suggestion_resolutions
WHEN EXISTS (SELECT 1 FROM speaker_suggestions parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.id IN (OLD.suggestion_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_recovery_entries_insert
BEFORE INSERT ON owned_audio_recovery_entries
WHEN EXISTS (SELECT 1 FROM owned_audio_removal_intents parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.plan_id IN (NEW.plan_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_recovery_entries_update
BEFORE UPDATE ON owned_audio_recovery_entries
WHEN EXISTS (SELECT 1 FROM owned_audio_removal_intents parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.plan_id IN (OLD.plan_id, NEW.plan_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_recovery_entries_delete
BEFORE DELETE ON owned_audio_recovery_entries
WHEN EXISTS (SELECT 1 FROM owned_audio_removal_intents parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.plan_id IN (OLD.plan_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_payload_releases_insert
BEFORE INSERT ON owned_audio_payload_releases
WHEN EXISTS (SELECT 1 FROM owned_audio_removal_intents parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.plan_id IN (NEW.plan_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_payload_releases_update
BEFORE UPDATE ON owned_audio_payload_releases
WHEN EXISTS (SELECT 1 FROM owned_audio_removal_intents parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.plan_id IN (OLD.plan_id, NEW.plan_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_owned_audio_payload_releases_delete
BEFORE DELETE ON owned_audio_payload_releases
WHEN EXISTS (SELECT 1 FROM owned_audio_removal_intents parent
             JOIN content_removal_intents i ON i.recording_id = parent.recording_id AND i.state = 'prepared'
             WHERE parent.plan_id IN (OLD.plan_id))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;


-- Enrollment binds either the declared recording or the actual track owner.
-- A new unbound legacy example affects every removal review.

CREATE TRIGGER prepared_content_voice_examples_insert
BEFORE INSERT ON voice_examples
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (json_extract(NEW.data, '$.recording_id')))
  OR EXISTS (SELECT 1 FROM tracks t JOIN content_removal_intents i
             ON i.recording_id = t.recording_id AND i.state = 'prepared'
             WHERE t.id IN (json_extract(NEW.data, '$.track_id')))
  OR (EXISTS (SELECT 1 FROM content_removal_intents WHERE state = 'prepared')
      AND (json_type(NEW.data, '$.recording_id') IS NOT 'text'
                 OR length(trim(json_extract(NEW.data, '$.recording_id'))) = 0
                 OR json_type(NEW.data, '$.track_id') IS NOT 'text'
                 OR length(trim(json_extract(NEW.data, '$.track_id'))) = 0))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_voice_examples_update
BEFORE UPDATE ON voice_examples
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (json_extract(OLD.data, '$.recording_id'), json_extract(NEW.data, '$.recording_id')))
  OR EXISTS (SELECT 1 FROM tracks t JOIN content_removal_intents i
             ON i.recording_id = t.recording_id AND i.state = 'prepared'
             WHERE t.id IN (json_extract(OLD.data, '$.track_id'), json_extract(NEW.data, '$.track_id')))
  OR (EXISTS (SELECT 1 FROM content_removal_intents WHERE state = 'prepared')
      AND (json_type(NEW.data, '$.recording_id') IS NOT 'text'
                 OR length(trim(json_extract(NEW.data, '$.recording_id'))) = 0
                 OR json_type(NEW.data, '$.track_id') IS NOT 'text'
                 OR length(trim(json_extract(NEW.data, '$.track_id'))) = 0))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_voice_examples_delete
BEFORE DELETE ON voice_examples
WHEN EXISTS (SELECT 1 FROM content_removal_intents
             WHERE state = 'prepared' AND recording_id IN (json_extract(OLD.data, '$.recording_id')))
  OR EXISTS (SELECT 1 FROM tracks t JOIN content_removal_intents i
             ON i.recording_id = t.recording_id AND i.state = 'prepared'
             WHERE t.id IN (json_extract(OLD.data, '$.track_id')))
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;


-- Scratch reviews hold bounded run IDs rather than a recording column.
-- Fail closed on a new ambiguous claim while any execution is prepared.

CREATE TRIGGER prepared_content_cleanup_reviews_insert
BEFORE INSERT ON cleanup_reviews
WHEN CASE WHEN EXISTS (SELECT 1 FROM content_removal_intents WHERE state = 'prepared')
     THEN CASE
           WHEN length(CAST(NEW.data AS BLOB)) > 524288
             OR json_type(NEW.data, '$.files') IS NOT 'array'
             OR json_array_length(NEW.data, '$.files') NOT BETWEEN 1 AND 128
             OR (SELECT count(*) FROM json_each(NEW.data) WHERE key = 'files') <> 1 THEN 1
           ELSE EXISTS (
               SELECT 1 FROM json_each(NEW.data, '$.files') f
               LEFT JOIN runs r ON r.id = CASE WHEN f.type = 'object' THEN json_extract(f.value, '$.run_id') END
               LEFT JOIN content_removal_intents i ON i.recording_id = r.recording_id AND i.state = 'prepared'
               WHERE r.id IS NULL OR i.operation_id IS NOT NULL
           )
         END
     ELSE 0 END
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_cleanup_reviews_update
BEFORE UPDATE ON cleanup_reviews
WHEN CASE WHEN EXISTS (SELECT 1 FROM content_removal_intents WHERE state = 'prepared')
     THEN CASE
           WHEN length(CAST(OLD.data AS BLOB)) > 524288
             OR json_type(OLD.data, '$.files') IS NOT 'array'
             OR json_array_length(OLD.data, '$.files') NOT BETWEEN 1 AND 128
             OR (SELECT count(*) FROM json_each(OLD.data) WHERE key = 'files') <> 1 THEN 1
           ELSE EXISTS (
               SELECT 1 FROM json_each(OLD.data, '$.files') f
               LEFT JOIN runs r ON r.id = CASE WHEN f.type = 'object' THEN json_extract(f.value, '$.run_id') END
               LEFT JOIN content_removal_intents i ON i.recording_id = r.recording_id AND i.state = 'prepared'
               WHERE r.id IS NULL OR i.operation_id IS NOT NULL
           )
         END OR CASE
           WHEN length(CAST(NEW.data AS BLOB)) > 524288
             OR json_type(NEW.data, '$.files') IS NOT 'array'
             OR json_array_length(NEW.data, '$.files') NOT BETWEEN 1 AND 128
             OR (SELECT count(*) FROM json_each(NEW.data) WHERE key = 'files') <> 1 THEN 1
           ELSE EXISTS (
               SELECT 1 FROM json_each(NEW.data, '$.files') f
               LEFT JOIN runs r ON r.id = CASE WHEN f.type = 'object' THEN json_extract(f.value, '$.run_id') END
               LEFT JOIN content_removal_intents i ON i.recording_id = r.recording_id AND i.state = 'prepared'
               WHERE r.id IS NULL OR i.operation_id IS NOT NULL
           )
         END
     ELSE 0 END
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;

CREATE TRIGGER prepared_content_cleanup_reviews_delete
BEFORE DELETE ON cleanup_reviews
WHEN CASE WHEN EXISTS (SELECT 1 FROM content_removal_intents WHERE state = 'prepared')
     THEN CASE
           WHEN length(CAST(OLD.data AS BLOB)) > 524288
             OR json_type(OLD.data, '$.files') IS NOT 'array'
             OR json_array_length(OLD.data, '$.files') NOT BETWEEN 1 AND 128
             OR (SELECT count(*) FROM json_each(OLD.data) WHERE key = 'files') <> 1 THEN 1
           ELSE EXISTS (
               SELECT 1 FROM json_each(OLD.data, '$.files') f
               LEFT JOIN runs r ON r.id = CASE WHEN f.type = 'object' THEN json_extract(f.value, '$.run_id') END
               LEFT JOIN content_removal_intents i ON i.recording_id = r.recording_id AND i.state = 'prepared'
               WHERE r.id IS NULL OR i.operation_id IS NOT NULL
           )
         END
     ELSE 0 END
BEGIN
    SELECT RAISE(ABORT, 'recording has prepared content removal');
END;
