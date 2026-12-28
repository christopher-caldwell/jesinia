INSERT INTO meeting_assistance_automatic(recording_id,finalization_id,kind,started_at)
VALUES (?1,?2,?3,?4) ON CONFLICT(recording_id,finalization_id,kind) DO NOTHING
