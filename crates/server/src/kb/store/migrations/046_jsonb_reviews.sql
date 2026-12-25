-- Replace normalized review and audit tables with one JSONB key-value table.
-- File contents, diffs, skill bundles, prompts, and step outputs live in RustFS S3.

DROP TABLE IF EXISTS review_audit_prompt_history;
DROP TABLE IF EXISTS review_findings;
DROP TABLE IF EXISTS review_audit_runs;
DROP TABLE IF EXISTS review_audits;
DROP TABLE IF EXISTS review_files;
DROP TABLE IF EXISTS review_revisions;
DROP TABLE IF EXISTS reviews;

CREATE TABLE reviews (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'draft'
        CHECK (status IN ('draft', 'open', 'changes_requested', 'approved', 'archived')),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    state JSONB NOT NULL
);

CREATE INDEX reviews_project_updated_idx ON reviews (project, updated_at DESC, id ASC);
CREATE INDEX reviews_status_updated_idx ON reviews (status, updated_at DESC, id ASC);
