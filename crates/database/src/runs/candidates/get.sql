SELECT id, base_revision, model, model_revision, whole_recording AS "whole_recording!: bool"
FROM transcript_candidates WHERE recording_id = ?1
