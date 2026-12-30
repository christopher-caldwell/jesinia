SELECT c.sequence AS "sequence!", c.data, c.profile_id, p.name AS "speaker_name?: String"
FROM corrections c
LEFT JOIN speaker_profiles p ON p.id = c.profile_id
WHERE c.segment_id = ?1 AND c.sequence <= ?2
ORDER BY c.sequence DESC
LIMIT ?3
