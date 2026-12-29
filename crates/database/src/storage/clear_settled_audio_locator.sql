UPDATE tracks
SET data = json_set(data,
    '$.path', '', '$.available', json('false'),
    '$.size_bytes', NULL, '$.modified_unix_ms', NULL,
    '$.provenance.intentional_removal_plan_id', ?8)
WHERE recording_id = ?1 AND id = ?2
    AND json_extract(data, '$.recording_id') = ?1 AND json_extract(data, '$.id') = ?2
    AND json_extract(data, '$.path') = ?3
    AND json_extract(data, '$.size_bytes') = ?4
    AND json_extract(data, '$.modified_unix_ms') = ?5
    AND lower(json_extract(data, '$.provenance.content_sha256')) = lower(?6)
    AND json_type(data, '$.available') = 'true'
    AND json_extract(data, '$.provenance.ownership') = ?7
RETURNING id
