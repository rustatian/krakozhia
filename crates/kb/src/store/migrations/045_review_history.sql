CREATE TABLE IF NOT EXISTS kb_reviews (
    id TEXT PRIMARY KEY,
    project_slug TEXT NOT NULL REFERENCES kb_projects(slug) ON DELETE CASCADE,
    repo_full_name TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    branch TEXT NOT NULL DEFAULT '',
    base_ref TEXT NOT NULL DEFAULT '',
    base_sha TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL CHECK (status IN ('open', 'changes_requested', 'approved')),
    depth TEXT NOT NULL DEFAULT 'standard' CHECK (depth IN ('quick', 'standard', 'deep')),
    current_revision INT NOT NULL DEFAULT 1,
    file_count INT NOT NULL DEFAULT 0,
    added_lines INT NOT NULL DEFAULT 0,
    deleted_lines INT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX IF NOT EXISTS kb_reviews_project_updated_idx
    ON kb_reviews (project_slug, updated_at DESC);
CREATE INDEX IF NOT EXISTS kb_reviews_status_updated_idx
    ON kb_reviews (status, updated_at DESC);

CREATE TABLE IF NOT EXISTS kb_review_revisions (
    review_id TEXT NOT NULL REFERENCES kb_reviews(id) ON DELETE CASCADE,
    revision INT NOT NULL,
    base_sha TEXT NOT NULL DEFAULT '',
    head_sha TEXT NOT NULL DEFAULT '',
    summary_md TEXT NOT NULL DEFAULT '',
    step_summary_md TEXT NOT NULL DEFAULT '',
    snapshot_origin TEXT NOT NULL DEFAULT 'commit'
        CHECK (snapshot_origin IN ('commit', 'working_tree')),
    depth TEXT NOT NULL DEFAULT 'standard'
        CHECK (depth IN ('quick', 'standard', 'deep')),
    created_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (review_id, revision)
);

CREATE TABLE IF NOT EXISTS kb_review_audits (
    id TEXT PRIMARY KEY,
    review_id TEXT NOT NULL REFERENCES kb_reviews(id) ON DELETE CASCADE,
    revision INT NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('full', 'delta')),
    depth TEXT NOT NULL DEFAULT 'standard'
        CHECK (depth IN ('quick', 'standard', 'deep')),
    base_revision INT NOT NULL DEFAULT 0,
    status TEXT NOT NULL CHECK (status IN (
        'reviewing',
        'awaiting_triage',
        'awaiting_human',
        'fixes_approved',
        'completed',
        'failed',
        'cancelled'
    )),
    summary_md TEXT NOT NULL DEFAULT '',
    error_message TEXT NOT NULL DEFAULT '',
    runs_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX IF NOT EXISTS kb_review_audits_review_rev_idx
    ON kb_review_audits (review_id, revision, created_at ASC);

CREATE TABLE IF NOT EXISTS kb_review_findings (
    review_id TEXT NOT NULL REFERENCES kb_reviews(id) ON DELETE CASCADE,
    finding_id BIGINT NOT NULL,
    audit_id TEXT NOT NULL REFERENCES kb_review_audits(id) ON DELETE CASCADE,
    revision INT NOT NULL,
    node_key TEXT NOT NULL DEFAULT '',
    found_by_nodes TEXT[] NOT NULL DEFAULT '{}',
    anchor_verified BOOLEAN NULL,
    duplicate_of_id BIGINT NULL,
    severity TEXT NOT NULL CHECK (severity IN ('critical', 'high', 'medium', 'low')),
    original_severity TEXT NULL CHECK (
        original_severity IS NULL
        OR original_severity IN ('critical', 'high', 'medium', 'low')
    ),
    likelihood TEXT NOT NULL CHECK (likelihood IN ('high', 'medium', 'low')),
    category TEXT NOT NULL CHECK (category IN (
        'bug',
        'security',
        'concurrency',
        'data_loss',
        'standards',
        'spec',
        'test',
        'performance',
        'simplification',
        'dead_test',
        'other'
    )),
    file_path TEXT NOT NULL DEFAULT '',
    side TEXT NOT NULL DEFAULT 'after' CHECK (side IN ('after', 'before', 'general')),
    start_line INT NOT NULL DEFAULT 0,
    end_line INT NOT NULL DEFAULT 0,
    code_snippet TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    body_md TEXT NOT NULL DEFAULT '',
    trigger_md TEXT NOT NULL DEFAULT '',
    suggested_fix_md TEXT NOT NULL DEFAULT '',
    references_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    verification_status TEXT NOT NULL DEFAULT 'pending' CHECK (verification_status IN (
        'pending',
        'verified',
        'verifier_dismissed',
        'unverified',
        'disputed',
        'human_dismissed'
    )),
    verifier_note TEXT NOT NULL DEFAULT '',
    dispute_note TEXT NOT NULL DEFAULT '',
    human_decision TEXT NOT NULL DEFAULT 'pending'
        CHECK (human_decision IN ('pending', 'approved', 'rejected')),
    fixed_in_revision INT NOT NULL DEFAULT 0,
    embedding_sha256 TEXT NOT NULL DEFAULT '',
    embedding_model TEXT NOT NULL DEFAULT '',
    search_text TEXT NOT NULL DEFAULT '',
    tsv tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('english', title || ' ' || file_path), 'A')
        || setweight(to_tsvector('english', verifier_note || ' ' || dispute_note), 'B')
        || setweight(to_tsvector('english', body_md || ' ' || trigger_md), 'C')
    ) STORED,
    embedding vector(1536) NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (review_id, finding_id)
);

CREATE INDEX IF NOT EXISTS kb_review_findings_audit_idx
    ON kb_review_findings (audit_id, finding_id);
CREATE INDEX IF NOT EXISTS kb_review_findings_filters_idx
    ON kb_review_findings (verification_status, severity, category);
CREATE INDEX IF NOT EXISTS kb_review_findings_nodes_gin_idx
    ON kb_review_findings USING gin (found_by_nodes);
CREATE INDEX IF NOT EXISTS kb_review_findings_tsv_gin_idx
    ON kb_review_findings USING gin (tsv);
CREATE INDEX IF NOT EXISTS kb_review_findings_search_trgm_idx
    ON kb_review_findings USING gin (search_text gin_trgm_ops);
CREATE INDEX IF NOT EXISTS kb_review_findings_embedding_hnsw_idx
    ON kb_review_findings USING hnsw (embedding vector_cosine_ops)
    WHERE embedding IS NOT NULL;
