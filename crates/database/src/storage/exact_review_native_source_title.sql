-- Native import metadata records the capture title independently of any
-- transcript title fallback. Require its source anchor and exact saved value.
SELECT coalesce((
    json_extract(metadata, '$.manifest.schema') = 'com.parakeet.local.capture'
    AND json_extract(metadata, '$.manifest.schemaVersion') IS 1
    AND source_key = 'parakeet:capture:' || lower(json_extract(metadata, '$.manifest.meeting.id'))
    AND json_type(metadata, '$.manifest.meeting.title') = 'text'
    AND json_extract(metadata, '$.manifest.meeting.title') = source_title
    AND (json_type(original, '$.manifest.meeting.title') IS NULL
         OR json_extract(original, '$.manifest.meeting.title') = source_title)
), 0) AS "proven!: bool"
FROM recordings WHERE id = ?1
