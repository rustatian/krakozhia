CREATE TABLE IF NOT EXISTS reviews (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    branch TEXT NOT NULL DEFAULT '',
    base_ref TEXT NOT NULL DEFAULT '',
    base_sha TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'open', 'changes_requested', 'approved', 'archived')),
    current_revision INT NOT NULL DEFAULT 1,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS reviews_project_updated_idx ON reviews (project, updated_at DESC);
CREATE INDEX IF NOT EXISTS reviews_status_updated_idx ON reviews (status, updated_at DESC);

CREATE TABLE IF NOT EXISTS review_revisions (
    review_id TEXT NOT NULL REFERENCES reviews(id) ON DELETE CASCADE,
    revision INT NOT NULL,
    head_sha TEXT NOT NULL DEFAULT '',
    summary_md TEXT NOT NULL DEFAULT '',
    tests_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    reading_order JSONB NOT NULL DEFAULT '[]'::jsonb,
    diagram_mermaid TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'ready')),
    source_agent TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (review_id, revision)
);

CREATE TABLE IF NOT EXISTS review_files (
    id BIGSERIAL PRIMARY KEY,
    review_id TEXT NOT NULL,
    revision INT NOT NULL,
    path TEXT NOT NULL,
    old_path TEXT NOT NULL DEFAULT '',
    change_type TEXT NOT NULL CHECK (change_type IN ('added', 'modified', 'deleted', 'renamed', 'context')),
    language TEXT NOT NULL DEFAULT '',
    added_lines INT NOT NULL DEFAULT 0,
    deleted_lines INT NOT NULL DEFAULT 0,
    before_content TEXT NOT NULL DEFAULT '',
    after_content TEXT NOT NULL DEFAULT '',
    unified_diff TEXT NOT NULL DEFAULT '',
    omitted_reason TEXT NOT NULL DEFAULT '',
    viewed BOOLEAN NOT NULL DEFAULT FALSE,
    FOREIGN KEY (review_id, revision) REFERENCES review_revisions(review_id, revision) ON DELETE CASCADE,
    UNIQUE (review_id, revision, path)
);

CREATE INDEX IF NOT EXISTS review_files_rev_idx ON review_files (review_id, revision, id);

CREATE TABLE IF NOT EXISTS review_why_notes (
    id BIGSERIAL PRIMARY KEY,
    review_id TEXT NOT NULL,
    revision INT NOT NULL,
    file_path TEXT NOT NULL,
    side TEXT NOT NULL DEFAULT 'after' CHECK (side IN ('after', 'before', 'file')),
    start_line INT NOT NULL DEFAULT 0,
    end_line INT NOT NULL DEFAULT 0,
    order_index INT NOT NULL DEFAULT 0,
    category TEXT NOT NULL DEFAULT '',
    body_md TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (review_id, revision) REFERENCES review_revisions(review_id, revision) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS review_why_notes_rev_idx ON review_why_notes (review_id, revision, order_index, id);

CREATE TABLE IF NOT EXISTS review_comments (
    id BIGSERIAL PRIMARY KEY,
    review_id TEXT NOT NULL REFERENCES reviews(id) ON DELETE CASCADE,
    revision INT NOT NULL,
    parent_id BIGINT REFERENCES review_comments(id) ON DELETE CASCADE,
    file_path TEXT NOT NULL DEFAULT '',
    side TEXT NOT NULL DEFAULT 'after' CHECK (side IN ('after', 'before', 'general')),
    start_line INT NOT NULL DEFAULT 0,
    end_line INT NOT NULL DEFAULT 0,
    code_snippet TEXT NOT NULL DEFAULT '',
    author TEXT NOT NULL CHECK (author IN ('human', 'agent')),
    body TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'addressed', 'resolved')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (review_id, revision) REFERENCES review_revisions(review_id, revision) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS review_comments_review_idx ON review_comments (review_id, status, id);
CREATE INDEX IF NOT EXISTS review_comments_parent_idx ON review_comments (parent_id) WHERE parent_id IS NOT NULL;
