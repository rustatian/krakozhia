ALTER TABLE learnings ADD COLUMN IF NOT EXISTS project TEXT NOT NULL DEFAULT '';

CREATE INDEX IF NOT EXISTS learnings_status_project_idx
    ON learnings (status, project, updated_at DESC);
