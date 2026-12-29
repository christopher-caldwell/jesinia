-- Member-first joins allow a recording and slot predicate to reach both
-- branches. A generated member with no segments expands to zero rows.
CREATE VIEW transcript_member_segments AS
SELECT m.slot, s.id, s.recording_id, s.run_id, s.start_ms, s.ordinal, s.data
FROM transcript_members m CROSS JOIN segments s
WHERE m.kind = 'import' AND s.recording_id = m.recording_id AND s.id = m.segment_id
UNION ALL
SELECT m.slot, s.id, s.recording_id, s.run_id, s.start_ms, s.ordinal, s.data
FROM transcript_members m CROSS JOIN segments s
WHERE m.kind = 'run' AND s.recording_id = m.recording_id AND s.run_id = m.run_id;

DROP VIEW current_transcript_segments;
CREATE VIEW current_transcript_segments AS
SELECT id, recording_id, run_id, start_ms, ordinal, data
FROM transcript_member_segments
WHERE slot = 'current';

-- Corrections store the effective text snapshot, including inherited text
-- on identity changes and the prior text on Undo.
CREATE VIEW current_transcript_search_text AS
SELECT s.recording_id,
       coalesce(
           (SELECT json_extract(c.data, '$.replacement_text')
            FROM corrections c WHERE c.segment_id = s.id ORDER BY c.sequence DESC LIMIT 1),
           json_extract(s.data, '$.text')
       ) AS text
FROM current_transcript_segments s;
