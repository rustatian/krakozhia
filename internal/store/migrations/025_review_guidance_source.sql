ALTER TABLE review_revisions
    ADD COLUMN IF NOT EXISTS guidance_from_revision INT NOT NULL DEFAULT 0;
