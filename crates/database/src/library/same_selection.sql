SELECT NOT EXISTS (
    SELECT 1 FROM transcript_members m
    WHERE m.recording_id = ?1 AND NOT EXISTS (
        SELECT 1 FROM transcript_members peer
        WHERE peer.recording_id = m.recording_id
          AND peer.slot = CASE m.slot WHEN 'original' THEN 'current' ELSE 'original' END
          AND peer.kind = m.kind AND peer.source_id = m.source_id
    )
) AS "same!: bool"
