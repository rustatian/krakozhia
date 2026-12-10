ALTER TABLE review_revisions
    ADD COLUMN IF NOT EXISTS diagram_json JSONB;
