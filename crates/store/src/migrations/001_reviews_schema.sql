CREATE TABLE IF NOT EXISTS reviews (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    repo_full_name TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    branch TEXT NOT NULL DEFAULT '',
    base_ref TEXT NOT NULL DEFAULT '',
    base_sha TEXT NOT NULL DEFAULT '',
    design_doc_md TEXT NOT NULL DEFAULT '',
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
    base_sha TEXT NOT NULL DEFAULT '',
    head_sha TEXT NOT NULL DEFAULT '',
    summary_md TEXT NOT NULL DEFAULT '',
    step_summary_md TEXT NOT NULL DEFAULT '',
    tests_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    reading_order JSONB NOT NULL DEFAULT '[]'::jsonb,
    diagram_mermaid TEXT NOT NULL DEFAULT '',
    diagram_json JSONB,
    guidance_from_revision INT NOT NULL DEFAULT 0,
    snapshot_origin TEXT NOT NULL DEFAULT 'commit' CHECK (snapshot_origin IN ('commit', 'working_tree')),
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
    before_sha TEXT NOT NULL DEFAULT '',
    after_sha TEXT NOT NULL DEFAULT '',
    unified_diff TEXT NOT NULL DEFAULT '',
    omitted_reason TEXT NOT NULL DEFAULT '',
    viewed BOOLEAN NOT NULL DEFAULT FALSE,
    FOREIGN KEY (review_id, revision) REFERENCES review_revisions(review_id, revision) ON DELETE CASCADE,
    UNIQUE (review_id, revision, path)
);

CREATE INDEX IF NOT EXISTS review_files_rev_idx ON review_files (review_id, revision, id);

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
    references_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (review_id, revision) REFERENCES review_revisions(review_id, revision) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS review_comments_review_idx ON review_comments (review_id, status, id);
CREATE INDEX IF NOT EXISTS review_comments_parent_idx ON review_comments (parent_id) WHERE parent_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS review_audits (
    id TEXT PRIMARY KEY,
    review_id TEXT NOT NULL REFERENCES reviews(id) ON DELETE CASCADE,
    revision INT NOT NULL,
    mode TEXT NOT NULL DEFAULT 'full' CHECK (mode IN ('full', 'delta')),
    base_revision INT NOT NULL DEFAULT 0 CHECK (base_revision >= 0),
    workflow_id TEXT NOT NULL DEFAULT '',
    workflow_run_id TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN (
        'queued',
        'reviewing',
        'awaiting_triage',
        'rebuttal_running',
        'awaiting_human',
        'fixes_approved',
        'completed',
        'failed',
        'cancelled'
    )),
    triage_summary_md TEXT NOT NULL DEFAULT '',
    error_message TEXT NOT NULL DEFAULT '',
    graph_edges_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    plan_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (review_id, revision) REFERENCES review_revisions(review_id, revision) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS review_audits_review_rev_idx
    ON review_audits (review_id, revision, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS review_audits_review_latest_idx
    ON review_audits (review_id, created_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS review_audit_runs (
    id BIGSERIAL PRIMARY KEY,
    audit_id TEXT NOT NULL REFERENCES review_audits(id) ON DELETE CASCADE,
    reviewer TEXT NOT NULL,
    node_key TEXT NOT NULL DEFAULT '',
    node_kind TEXT NOT NULL DEFAULT 'reviewer',
    label TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    reasoning_effort TEXT NOT NULL DEFAULT '',
    focus_md TEXT NOT NULL DEFAULT '',
    target_bundles TEXT[] NOT NULL DEFAULT '{}',
    assigned_skills TEXT[] NOT NULL DEFAULT '{}',
    raw_finding_count INT NOT NULL DEFAULT 0,
    skip_reason TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'queued',
    stage_message TEXT NOT NULL DEFAULT '',
    session_id TEXT NOT NULL DEFAULT '',
    summary_md TEXT NOT NULL DEFAULT '',
    error_message TEXT NOT NULL DEFAULT '',
    prompt_md TEXT NOT NULL DEFAULT '',
    injected_context_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    started_at TIMESTAMPTZ,
    finished_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT review_audit_runs_audit_id_node_key_key UNIQUE (audit_id, node_key),
    CONSTRAINT review_audit_runs_node_key_check CHECK (btrim(node_key) <> ''),
    CONSTRAINT review_audit_runs_node_kind_check CHECK (
        node_kind IN ('gate', 'planner', 'reviewer', 'specialist', 'synthesizer')
    ),
    CONSTRAINT review_audit_runs_status_check CHECK (
        status IN ('queued', 'running', 'completed', 'failed', 'cancelled', 'skipped')
    ),
    CONSTRAINT review_audit_runs_raw_finding_count_check CHECK (raw_finding_count >= 0)
);

CREATE INDEX IF NOT EXISTS review_audit_runs_audit_idx ON review_audit_runs (audit_id, id);

CREATE TABLE IF NOT EXISTS review_findings (
    id BIGSERIAL PRIMARY KEY,
    audit_id TEXT NOT NULL REFERENCES review_audits(id) ON DELETE CASCADE,
    review_id TEXT NOT NULL REFERENCES reviews(id) ON DELETE CASCADE,
    revision INT NOT NULL,
    reviewer TEXT NOT NULL,
    node_key TEXT NOT NULL DEFAULT '',
    found_by_nodes TEXT[] NOT NULL DEFAULT '{}',
    anchor_verified BOOLEAN,
    duplicate_of_id BIGINT REFERENCES review_findings(id) ON DELETE SET NULL,
    severity TEXT NOT NULL CHECK (severity IN ('critical', 'high', 'medium', 'low')),
    likelihood TEXT NOT NULL DEFAULT 'medium' CHECK (likelihood IN ('high', 'medium', 'low')),
    category TEXT NOT NULL DEFAULT 'bug' CHECK (category IN (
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
    start_line INT NOT NULL DEFAULT 0 CHECK (start_line >= 0),
    end_line INT NOT NULL DEFAULT 0 CHECK (end_line >= 0),
    code_snippet TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL,
    body_md TEXT NOT NULL,
    trigger_md TEXT NOT NULL DEFAULT '',
    suggested_fix_md TEXT NOT NULL DEFAULT '',
    references_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    triage_status TEXT NOT NULL DEFAULT 'pending' CHECK (triage_status IN ('pending', 'confirmed', 'disputed', 'dismissed')),
    main_agent_note TEXT NOT NULL DEFAULT '',
    main_agent_rebuttals INT NOT NULL DEFAULT 0 CHECK (main_agent_rebuttals >= 0),
    human_decision TEXT NOT NULL DEFAULT 'pending' CHECK (human_decision IN ('pending', 'approved', 'rejected')),
    fixed_in_revision INT NOT NULL DEFAULT 0 CHECK (fixed_in_revision >= 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (review_id, revision) REFERENCES review_revisions(review_id, revision) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS review_findings_audit_idx ON review_findings (audit_id, id);
CREATE INDEX IF NOT EXISTS review_findings_review_rev_idx
    ON review_findings (review_id, revision, triage_status, human_decision);

CREATE TABLE IF NOT EXISTS review_finding_messages (
    id BIGSERIAL PRIMARY KEY,
    finding_id BIGINT NOT NULL REFERENCES review_findings(id) ON DELETE CASCADE,
    reply_to_message_id BIGINT REFERENCES review_finding_messages(id) ON DELETE SET NULL,
    author TEXT NOT NULL CHECK (author IN ('main_agent', 'human', 'reviewer')),
    reviewer TEXT NOT NULL DEFAULT '',
    stance TEXT NOT NULL DEFAULT '' CHECK (stance IN ('', 'challenge', 'question', 'maintained', 'revised', 'withdrawn', 'failed')),
    body_md TEXT NOT NULL,
    references_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS review_finding_messages_finding_idx ON review_finding_messages (finding_id, id);
CREATE UNIQUE INDEX IF NOT EXISTS review_finding_messages_reply_unique_idx
    ON review_finding_messages (finding_id, reply_to_message_id)
    WHERE author = 'reviewer' AND reply_to_message_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS review_audit_prompt_history (
    id BIGSERIAL PRIMARY KEY,
    audit_id TEXT NOT NULL REFERENCES review_audits(id) ON DELETE CASCADE,
    node_key TEXT NOT NULL,
    attempt INT NOT NULL DEFAULT 1 CHECK (attempt >= 1),
    phase TEXT NOT NULL CHECK (phase IN ('pass1', 'followup', 'planner', 'synthesizer')),
    finding_id            BIGINT REFERENCES review_findings(id) ON DELETE SET NULL,
    message_id            BIGINT REFERENCES review_finding_messages(id) ON DELETE SET NULL,
    prompt_md             TEXT NOT NULL,
    injected_context_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (btrim(node_key) <> '')
);

CREATE INDEX IF NOT EXISTS review_audit_prompt_history_audit_node_idx
    ON review_audit_prompt_history (audit_id, node_key, id DESC);
CREATE INDEX IF NOT EXISTS review_audit_prompt_history_finding_idx
    ON review_audit_prompt_history (finding_id)
    WHERE finding_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS review_audit_prompt_history_message_idx
    ON review_audit_prompt_history (message_id)
    WHERE message_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS review_skills (
    name          TEXT PRIMARY KEY,
    description   TEXT NOT NULL,
    project       TEXT NOT NULL DEFAULT '',
    languages     TEXT[] NOT NULL DEFAULT '{}',
    path_patterns TEXT[] NOT NULL DEFAULT '{}',
    lenses        TEXT[] NOT NULL DEFAULT '{}',
    overlay_md    TEXT NOT NULL DEFAULT '',
    content_hash  TEXT NOT NULL,
    enabled       BOOLEAN NOT NULL DEFAULT TRUE,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (btrim(name) <> ''),
    CHECK (btrim(description) <> ''),
    CHECK (btrim(content_hash) <> '')
);

CREATE INDEX IF NOT EXISTS review_skills_project_idx
    ON review_skills (project)
    WHERE enabled = TRUE;
CREATE INDEX IF NOT EXISTS review_skills_languages_gin_idx
    ON review_skills USING GIN (languages)
    WHERE enabled = TRUE;

CREATE TABLE IF NOT EXISTS review_skill_files (
    skill_name TEXT NOT NULL REFERENCES review_skills(name) ON DELETE CASCADE,
    rel_path   TEXT NOT NULL,
    content    BYTEA NOT NULL,
    executable BOOLEAN NOT NULL DEFAULT FALSE,
    sha256     TEXT NOT NULL,
    PRIMARY KEY (skill_name, rel_path),
    CHECK (btrim(rel_path) <> ''),
    CHECK (btrim(sha256) <> '')
);
