ALTER TABLE chat_sessions
    ADD COLUMN IF NOT EXISTS learnings_hash TEXT NOT NULL DEFAULT '';

INSERT INTO enrichment_jobs (job_type, target_kind, target_id)
SELECT 'extract_learnings', 'chat', id
FROM chat_sessions
WHERE raw_excerpt <> '' AND learnings_hash <> transcript_hash
ON CONFLICT (job_type, target_kind, target_id) WHERE status = 'pending' DO NOTHING;
