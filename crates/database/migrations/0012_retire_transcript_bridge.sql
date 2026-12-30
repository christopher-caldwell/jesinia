-- Schema 0011 already materialized Original, Current and ambiguity. Retire
-- inference without recomputing selection or touching historical evidence.
DROP TRIGGER transcript_completed_run_insert;
DROP TRIGGER sync_legacy_transcript_membership;
DROP VIEW sync_legacy_transcript;
DROP VIEW transcript_legacy_ambiguity;
DROP VIEW transcript_original_candidates;
DROP VIEW transcript_first_cohort;
DROP VIEW transcript_complete_cohorts;
DROP VIEW transcript_cohort_runs;
DROP VIEW transcript_source_tracks;
DROP VIEW transcript_legacy_current_members;
DROP VIEW transcript_import_members;
DROP VIEW transcript_legacy_eligible_runs;
DROP VIEW transcript_full_runs;
DROP TABLE transcript_legacy_sync_scope;
