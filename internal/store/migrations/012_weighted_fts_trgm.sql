ALTER TABLE documents
    ADD COLUMN IF NOT EXISTS tsv_en tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('english', title), 'A') ||
        setweight(to_tsvector('english', coalesce(summary, '')), 'B')
    ) STORED,
    ADD COLUMN IF NOT EXISTS tsv_simple tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('simple', title), 'A') ||
        setweight(to_tsvector('simple', coalesce(summary, '')), 'B')
    ) STORED;

CREATE INDEX IF NOT EXISTS documents_tsv_en_idx ON documents USING GIN (tsv_en);
CREATE INDEX IF NOT EXISTS documents_tsv_simple_idx ON documents USING GIN (tsv_simple);

ALTER TABLE chunks
    DROP COLUMN IF EXISTS tsv_en,
    DROP COLUMN IF EXISTS tsv_simple;

ALTER TABLE chunks
    ADD COLUMN tsv_en tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('english', heading_path), 'A') ||
        setweight(to_tsvector('english', coalesce(context_prefix, '')), 'B') ||
        setweight(to_tsvector('english', content), 'C')
    ) STORED,
    ADD COLUMN tsv_simple tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('simple', heading_path), 'A') ||
        setweight(to_tsvector('simple', coalesce(context_prefix, '')), 'B') ||
        setweight(to_tsvector('simple', content), 'C')
    ) STORED;

CREATE INDEX IF NOT EXISTS chunks_tsv_en_idx ON chunks USING GIN (tsv_en);
CREATE INDEX IF NOT EXISTS chunks_tsv_simple_idx ON chunks USING GIN (tsv_simple);
CREATE INDEX IF NOT EXISTS chunks_trgm_idx ON chunks USING GIN ((heading_path || ' ' || content) gin_trgm_ops);

ALTER TABLE notes
    DROP COLUMN IF EXISTS tsv_en,
    DROP COLUMN IF EXISTS tsv_simple;

ALTER TABLE notes
    ADD COLUMN tsv_en tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('english', name), 'A') ||
        setweight(to_tsvector('english', description || ' ' || coalesce(summary, '')), 'B') ||
        setweight(to_tsvector('english', content), 'C')
    ) STORED,
    ADD COLUMN tsv_simple tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('simple', name), 'A') ||
        setweight(to_tsvector('simple', description || ' ' || coalesce(summary, '')), 'B') ||
        setweight(to_tsvector('simple', content), 'C')
    ) STORED;

CREATE INDEX IF NOT EXISTS notes_tsv_en_idx ON notes USING GIN (tsv_en);
CREATE INDEX IF NOT EXISTS notes_tsv_simple_idx ON notes USING GIN (tsv_simple);
CREATE INDEX IF NOT EXISTS notes_trgm_idx ON notes USING GIN ((name || ' ' || description || ' ' || content) gin_trgm_ops);

ALTER TABLE github_items
    DROP COLUMN IF EXISTS tsv_en,
    DROP COLUMN IF EXISTS tsv_simple;

ALTER TABLE github_items
    ADD COLUMN tsv_en tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('english', title || ' ' || repo_full_name), 'A') ||
        setweight(to_tsvector('english', issue_type || ' ' || milestone_title || ' ' || labels_text), 'B') ||
        setweight(to_tsvector('english', body), 'C')
    ) STORED,
    ADD COLUMN tsv_simple tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('simple', title || ' ' || repo_full_name), 'A') ||
        setweight(to_tsvector('simple', issue_type || ' ' || milestone_title || ' ' || labels_text), 'B') ||
        setweight(to_tsvector('simple', body), 'C')
    ) STORED;

CREATE INDEX IF NOT EXISTS github_items_tsv_en_idx ON github_items USING GIN (tsv_en);
CREATE INDEX IF NOT EXISTS github_items_tsv_simple_idx ON github_items USING GIN (tsv_simple);
CREATE INDEX IF NOT EXISTS github_items_trgm_idx ON github_items USING GIN ((repo_full_name || ' ' || title || ' ' || body) gin_trgm_ops);

ALTER TABLE learnings
    ADD COLUMN IF NOT EXISTS tsv_en tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('english', title), 'A') ||
        setweight(to_tsvector('english', content), 'B')
    ) STORED,
    ADD COLUMN IF NOT EXISTS tsv_simple tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('simple', title), 'A') ||
        setweight(to_tsvector('simple', content), 'B')
    ) STORED;

CREATE INDEX IF NOT EXISTS learnings_tsv_en_idx ON learnings USING GIN (tsv_en);
CREATE INDEX IF NOT EXISTS learnings_tsv_simple_idx ON learnings USING GIN (tsv_simple);
CREATE INDEX IF NOT EXISTS learnings_trgm_idx ON learnings USING GIN ((title || ' ' || content) gin_trgm_ops);
