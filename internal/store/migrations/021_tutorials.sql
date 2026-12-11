CREATE TABLE IF NOT EXISTS tutorials (
    id TEXT PRIMARY KEY,
    review_id TEXT REFERENCES reviews(id) ON DELETE SET NULL,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    subtitle TEXT NOT NULL DEFAULT '',
    language TEXT NOT NULL DEFAULT '',
    focus_prompt TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'requested' CHECK (status IN ('requested', 'generating', 'ready', 'failed', 'cancelled')),
    status_message TEXT NOT NULL DEFAULT '',
    error_message TEXT NOT NULL DEFAULT '',
    overview_md TEXT NOT NULL DEFAULT '',
    scope_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    diagram_json JSONB,
    sources_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    source_agent TEXT NOT NULL DEFAULT '',
    source_conversation_id TEXT NOT NULL DEFAULT '',
    worker_id TEXT NOT NULL DEFAULT '',
    heartbeat_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS tutorials_project_updated_idx ON tutorials (project, updated_at DESC);
CREATE INDEX IF NOT EXISTS tutorials_status_updated_idx ON tutorials (status, updated_at DESC);
CREATE INDEX IF NOT EXISTS tutorials_review_idx ON tutorials (review_id) WHERE review_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS tutorial_steps (
    id BIGSERIAL PRIMARY KEY,
    tutorial_id TEXT NOT NULL REFERENCES tutorials(id) ON DELETE CASCADE,
    step_index INT NOT NULL CHECK (step_index >= 0),
    title TEXT NOT NULL DEFAULT '',
    summary_md TEXT NOT NULL DEFAULT '',
    commit_sha TEXT NOT NULL DEFAULT '',
    completed BOOLEAN NOT NULL DEFAULT FALSE,
    visuals_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    sections_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    checks_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tutorial_id, step_index)
);

CREATE TABLE IF NOT EXISTS tutorial_files (
    id BIGSERIAL PRIMARY KEY,
    tutorial_id TEXT NOT NULL,
    step_index INT NOT NULL,
    path TEXT NOT NULL,
    change_type TEXT NOT NULL CHECK (change_type IN ('added', 'modified', 'deleted', 'renamed')),
    language TEXT NOT NULL DEFAULT '',
    added_lines INT NOT NULL DEFAULT 0,
    deleted_lines INT NOT NULL DEFAULT 0,
    before_content TEXT NOT NULL DEFAULT '',
    after_content TEXT NOT NULL DEFAULT '',
    unified_diff TEXT NOT NULL DEFAULT '',
    UNIQUE (tutorial_id, step_index, path),
    FOREIGN KEY (tutorial_id, step_index) REFERENCES tutorial_steps(tutorial_id, step_index) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS tutorial_notes (
    id BIGSERIAL PRIMARY KEY,
    tutorial_id TEXT NOT NULL,
    step_index INT NOT NULL,
    file_path TEXT NOT NULL,
    start_line INT NOT NULL CHECK (start_line >= 1),
    end_line INT NOT NULL CHECK (end_line >= start_line),
    order_index INT NOT NULL DEFAULT 0,
    category TEXT NOT NULL DEFAULT 'why' CHECK (category IN ('why', 'invariant', 'gotcha', 'skip_risk')),
    body_md TEXT NOT NULL,
    references_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (tutorial_id, step_index) REFERENCES tutorial_steps(tutorial_id, step_index) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS tutorial_notes_step_idx ON tutorial_notes (tutorial_id, step_index, order_index, id);

CREATE TABLE IF NOT EXISTS tutorial_comments (
    id BIGSERIAL PRIMARY KEY,
    tutorial_id TEXT NOT NULL REFERENCES tutorials(id) ON DELETE CASCADE,
    step_index INT NOT NULL DEFAULT 0,
    parent_id BIGINT REFERENCES tutorial_comments(id) ON DELETE CASCADE,
    file_path TEXT NOT NULL DEFAULT '',
    side TEXT NOT NULL DEFAULT 'file' CHECK (side IN ('file', 'general')),
    start_line INT NOT NULL DEFAULT 0,
    end_line INT NOT NULL DEFAULT 0,
    code_snippet TEXT NOT NULL DEFAULT '',
    author TEXT NOT NULL CHECK (author IN ('human', 'agent')),
    body TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'addressed', 'resolved')),
    references_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS tutorial_comments_tut_idx ON tutorial_comments (tutorial_id, id);
CREATE INDEX IF NOT EXISTS tutorial_comments_status_idx ON tutorial_comments (tutorial_id, status, id);
CREATE INDEX IF NOT EXISTS tutorial_comments_parent_idx ON tutorial_comments (parent_id) WHERE parent_id IS NOT NULL;
