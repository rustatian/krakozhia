CREATE EXTENSION IF NOT EXISTS vector;
CREATE EXTENSION IF NOT EXISTS pg_trgm;

CREATE TABLE IF NOT EXISTS kb_projects (
    slug TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    parent_slug TEXT NULL REFERENCES kb_projects(slug) ON DELETE RESTRICT,
    description TEXT NOT NULL DEFAULT '',
    repo_full_name TEXT NOT NULL DEFAULT '',
    metadata_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (parent_slug IS NULL OR parent_slug <> slug)
);

CREATE INDEX IF NOT EXISTS kb_projects_parent_slug_idx
    ON kb_projects (parent_slug)
    WHERE parent_slug IS NOT NULL;

CREATE TABLE IF NOT EXISTS kb_documents (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    project_slug TEXT NOT NULL REFERENCES kb_projects(slug) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('doc', 'note')),
    title TEXT NOT NULL,
    source_ref TEXT NOT NULL DEFAULT '',
    body_md TEXT NOT NULL,
    tags TEXT[] NOT NULL DEFAULT '{}',
    content_sha256 TEXT NOT NULL,
    embedding_model TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX IF NOT EXISTS kb_documents_project_source_ref_uidx
    ON kb_documents (project_slug, source_ref)
    WHERE source_ref <> '';
CREATE INDEX IF NOT EXISTS kb_documents_project_updated_idx
    ON kb_documents (project_slug, updated_at DESC);
CREATE INDEX IF NOT EXISTS kb_documents_tags_gin_idx
    ON kb_documents USING gin (tags);

CREATE TABLE IF NOT EXISTS kb_chunks (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    doc_id UUID NOT NULL REFERENCES kb_documents(id) ON DELETE CASCADE,
    chunk_index INT NOT NULL,
    heading TEXT NOT NULL DEFAULT '',
    content TEXT NOT NULL,
    tsv tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('english', coalesce(heading, '')), 'A')
        || setweight(to_tsvector('english', content), 'B')
    ) STORED,
    embedding vector(1536) NULL,
    UNIQUE (doc_id, chunk_index)
);

CREATE INDEX IF NOT EXISTS kb_chunks_tsv_gin_idx
    ON kb_chunks USING gin (tsv);
CREATE INDEX IF NOT EXISTS kb_chunks_content_trgm_idx
    ON kb_chunks USING gin (content gin_trgm_ops);
CREATE INDEX IF NOT EXISTS kb_chunks_embedding_hnsw_idx
    ON kb_chunks USING hnsw (embedding vector_cosine_ops)
    WHERE embedding IS NOT NULL;

CREATE TABLE IF NOT EXISTS kb_benchmarks (
    id UUID PRIMARY KEY DEFAULT uuidv7(),
    project_slug TEXT NOT NULL REFERENCES kb_projects(slug) ON DELETE CASCADE,
    suite TEXT NOT NULL,
    name TEXT NOT NULL,
    commit_sha TEXT NOT NULL DEFAULT '',
    branch TEXT NOT NULL DEFAULT '',
    env_label TEXT NOT NULL DEFAULT '',
    metrics_json JSONB NOT NULL,
    params_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    notes_md TEXT NOT NULL DEFAULT '',
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS kb_benchmarks_lookup_idx
    ON kb_benchmarks (project_slug, suite, name, recorded_at DESC);
CREATE INDEX IF NOT EXISTS kb_benchmarks_commit_idx
    ON kb_benchmarks (commit_sha)
    WHERE commit_sha <> '';
