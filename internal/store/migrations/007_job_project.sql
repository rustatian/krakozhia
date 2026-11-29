ALTER TABLE enrichment_jobs
    ADD COLUMN IF NOT EXISTS project TEXT NOT NULL DEFAULT '';

UPDATE enrichment_jobs j
SET project = CASE
    WHEN j.target_kind IN ('project', 'org') THEN j.target_id
    WHEN j.target_kind = 'doc' THEN coalesce((SELECT d.project FROM documents d WHERE d.id = j.target_id), split_part(j.target_id, '/', 1))
    WHEN j.target_kind = 'note' THEN coalesce((SELECT n.project FROM notes n WHERE n.id = j.target_id), '')
    WHEN j.target_kind = 'chat' THEN coalesce((SELECT c.project FROM chat_sessions c WHERE c.id = j.target_id), '')
    WHEN j.target_kind = 'github' THEN coalesce((SELECT g.project FROM github_items g WHERE g.id = j.target_id), '')
    ELSE ''
END
WHERE j.project = '';

CREATE INDEX IF NOT EXISTS enrichment_jobs_project_idx
    ON enrichment_jobs (project, updated_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS enrichment_jobs_github_target_idx
    ON enrichment_jobs (target_id)
    WHERE target_kind = 'github';
