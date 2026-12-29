SELECT
    (SELECT count(*) FROM transcript_member_segments WHERE recording_id = ?1 AND slot = 'current') AS "current!: i64",
    (SELECT count(*) FROM transcript_member_segments WHERE recording_id = ?1 AND slot = 'original') AS "original!: i64"
