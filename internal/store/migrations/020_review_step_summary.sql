ALTER TABLE review_revisions
    ADD COLUMN IF NOT EXISTS step_summary_md TEXT NOT NULL DEFAULT '';
