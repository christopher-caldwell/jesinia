SELECT revision, correction_sequence,
       current_ambiguous AS "current_ambiguous!: bool",
       history_ambiguous AS "history_ambiguous!: bool",
       EXISTS (SELECT 1 FROM transcript_members WHERE recording_id = ?1 AND slot = 'original') AS "original_selected!: bool",
       EXISTS (SELECT 1 FROM transcript_members WHERE recording_id = ?1 AND slot = 'current') AS "current_selected!: bool",
       EXISTS (SELECT 1 FROM transcript_member_segments WHERE recording_id = ?1 AND slot = 'original') AS "original_has_segments!: bool",
       EXISTS (SELECT 1 FROM current_transcript_segments WHERE recording_id = ?1) AS "current_has_segments!: bool"
FROM transcript_state WHERE recording_id = ?1
