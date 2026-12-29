UPDATE runs SET status = 'interrupted',
    data = json_set(data, '$.status', 'interrupted', '$.completed_at', ?2,
                    '$.error', 'Transcript candidate discarded',
                    '$.configuration.cancellation_requested_at',
                    coalesce(json_extract(data, '$.configuration.cancellation_requested_at'), ?2))
WHERE status = 'running' AND id IN (
    SELECT run_id FROM transcript_candidate_sources WHERE candidate_id = ?1
)
