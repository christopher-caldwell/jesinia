SELECT EXISTS (
           SELECT 1 FROM voice_examples WHERE json_extract(data, '$.recording_id') = ?1
       ) OR EXISTS (
           SELECT 1 FROM tracks t
           WHERE t.recording_id = ?1 AND EXISTS (
               SELECT 1 FROM voice_examples v
               WHERE json_extract(v.data, '$.track_id') = +t.id
           )
       ) AS "enrollment!: bool",
       COALESCE(s.correction_sequence > 0, 0) AS "saved_corrections!: bool",
       EXISTS (
           SELECT 1 FROM meeting_notes_revisions WHERE recording_id = ?1
       ) AS "saved_notes!: bool",
       EXISTS (
           SELECT 1 FROM transcript_cleanup_versions WHERE recording_id = ?1
       ) AS "saved_cleanup!: bool",
       EXISTS (
           SELECT 1 FROM dictations WHERE recording_id = ?1
       ) AS "dictation_receipt!: bool",
       EXISTS (
           SELECT 1 FROM meeting_assistance_automatic WHERE recording_id = ?1 AND outcome IS NULL
       ) AS "unfinished_assistance!: bool"
FROM recordings r
LEFT JOIN transcript_state s ON s.recording_id = r.id
WHERE r.id = ?1
