INSERT INTO me_designation(singleton,profile_id)
SELECT 1,id FROM speaker_profiles WHERE id=?1
ON CONFLICT(singleton) DO UPDATE SET profile_id=excluded.profile_id
