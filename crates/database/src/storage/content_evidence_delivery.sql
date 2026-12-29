SELECT json_object(
    'id', id,
    'receipt_id', CASE WHEN json_type(data, '$.id') = 'text' THEN json_extract(data, '$.id') END,
    'receipt_recording_id', CASE WHEN json_type(data, '$.recording_id') = 'text' THEN json_extract(data, '$.recording_id') END,
    'status', CASE WHEN json_type(data, '$.status') = 'text' THEN json_extract(data, '$.status') END,
    'failed', json(iif(json_extract(data, '$.failure') IS NOT NULL, 'true', 'false')),
    'insertion', CASE WHEN json_type(data, '$.insertion') = 'object' THEN json_object(
        'method', json_extract(data, '$.insertion.method'),
        'verification', json_extract(data, '$.insertion.verification'),
        'clipboard_status', json_extract(data, '$.insertion.clipboard_status')
    ) END
) AS "fact!: String"
FROM dictations
WHERE recording_id = ?1
LIMIT 2
