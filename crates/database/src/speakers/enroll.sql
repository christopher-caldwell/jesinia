INSERT INTO voice_examples(id,profile_id,data,source_segment_id,source_decision_id)
VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO NOTHING
