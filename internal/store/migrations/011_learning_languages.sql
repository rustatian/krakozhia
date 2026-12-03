ALTER TABLE learnings ADD COLUMN IF NOT EXISTS languages TEXT[] NOT NULL DEFAULT '{}';

CREATE INDEX IF NOT EXISTS learnings_languages_gin_idx
    ON learnings USING GIN (languages);
