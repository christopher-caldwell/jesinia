SELECT json_object(
    'id', id,
    'kind', CASE WHEN json_type(data, '$.kind') = 'text' THEN json_extract(data, '$.kind') END,
    'partial', json(iif(
        json_extract(data, '$.provenance.unmapped_capture_gaps') = 1
        OR json_extract(data, '$.provenance.alignment.droppedBuffers') > 0
        OR json_array_length(data, '$.provenance.alignment.errors') > 0
        OR json_array_length(data, '$.provenance.alignment.gaps') > 0,
        'true', 'false'))
) AS "fact!: String"
FROM tracks
WHERE recording_id = ?1
LIMIT ?2
