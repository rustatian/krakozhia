CREATE TABLE IF NOT EXISTS resources (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL DEFAULT '',
    languages TEXT[] NOT NULL DEFAULT '{}',
    languages_text TEXT NOT NULL DEFAULT '',
    topics TEXT[] NOT NULL DEFAULT '{}',
    topics_text TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    url TEXT NOT NULL,
    when_to_read TEXT NOT NULL,
    notes TEXT NOT NULL DEFAULT '',
    source_agent TEXT NOT NULL DEFAULT '',
    embedding vector(1024),
    tsv_en tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('english', title || ' ' || topics_text || ' ' || languages_text), 'A') ||
        setweight(to_tsvector('english', when_to_read), 'B') ||
        setweight(to_tsvector('english', notes), 'C')
    ) STORED,
    tsv_simple tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('simple', title || ' ' || topics_text || ' ' || languages_text), 'A') ||
        setweight(to_tsvector('simple', when_to_read), 'B') ||
        setweight(to_tsvector('simple', notes), 'C')
    ) STORED,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS resources_project_updated_idx ON resources (project, updated_at DESC);
CREATE INDEX IF NOT EXISTS resources_languages_idx ON resources USING GIN (languages);
CREATE INDEX IF NOT EXISTS resources_topics_idx ON resources USING GIN (topics);
CREATE INDEX IF NOT EXISTS resources_tsv_en_idx ON resources USING GIN (tsv_en);
CREATE INDEX IF NOT EXISTS resources_tsv_simple_idx ON resources USING GIN (tsv_simple);
CREATE INDEX IF NOT EXISTS resources_trgm_idx ON resources USING GIN ((title || ' ' || topics_text || ' ' || languages_text || ' ' || when_to_read || ' ' || notes) gin_trgm_ops);
