INSERT INTO audio_preferences(id,data)
SELECT 1,?1 WHERE ?2=0 OR EXISTS(SELECT 1 FROM audio_preferences WHERE id=1)
ON CONFLICT(id) DO UPDATE SET data=excluded.data
WHERE coalesce(json_extract(audio_preferences.data,'$.revision'),0)=?2
