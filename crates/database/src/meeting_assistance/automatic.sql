SELECT kind, started_at, outcome FROM meeting_assistance_automatic WHERE recording_id=?1 ORDER BY started_at DESC, kind
