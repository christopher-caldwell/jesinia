SELECT EXISTS (
    SELECT 1 FROM owned_audio_removal_intents WHERE recording_id = ?1 AND restored_at_ms IS NULL AND released_at_ms IS NULL
) AS "reserved!: bool"
