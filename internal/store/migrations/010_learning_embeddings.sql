ALTER TABLE learnings
    ADD COLUMN IF NOT EXISTS embedding vector(1024);
