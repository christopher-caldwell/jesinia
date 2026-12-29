SELECT EXISTS (
    SELECT 1 FROM voice_examples INDEXED BY voice_examples_uncertain_ref
    WHERE json_type(data, '$.recording_id') IS NOT 'text'
       OR length(trim(json_extract(data, '$.recording_id'))) = 0
       OR json_type(data, '$.track_id') IS NOT 'text'
       OR length(trim(json_extract(data, '$.track_id'))) = 0
) AS "uncertain!: bool"
