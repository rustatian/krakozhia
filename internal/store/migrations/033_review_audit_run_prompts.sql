ALTER TABLE review_audit_runs
    ADD COLUMN IF NOT EXISTS prompt_md TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS injected_context_json JSONB NOT NULL DEFAULT '[]'::jsonb;
