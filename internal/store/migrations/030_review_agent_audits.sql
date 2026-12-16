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
    status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'running', 'completed', 'failed', 'cancelled')),
    stage_message TEXT NOT NULL DEFAULT '',
    session_id TEXT NOT NULL DEFAULT '',
    summary_md TEXT NOT NULL DEFAULT '',
    error_message TEXT NOT NULL DEFAULT '',
    started_at TIMESTAMPTZ,
    finished_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (audit_id, reviewer)
);

CREATE INDEX IF NOT EXISTS review_audit_runs_audit_idx ON review_audit_runs (audit_id, id);

CREATE TABLE IF NOT EXISTS review_findings (
    id BIGSERIAL PRIMARY KEY,
    audit_id TEXT NOT NULL REFERENCES review_audits(id) ON DELETE CASCADE,
    review_id TEXT NOT NULL REFERENCES reviews(id) ON DELETE CASCADE,
    revision INT NOT NULL,
    reviewer TEXT NOT NULL,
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
    stance TEXT NOT NULL DEFAULT '' CHECK (stance IN ('', 'challenge', 'question', 'maintained', 'revised', 'withdrawn')),
    body_md TEXT NOT NULL,
    references_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS review_finding_messages_finding_idx ON review_finding_messages (finding_id, id);
CREATE UNIQUE INDEX IF NOT EXISTS review_finding_messages_reply_unique_idx
    ON review_finding_messages (finding_id, reply_to_message_id)
    WHERE author = 'reviewer' AND reply_to_message_id IS NOT NULL;
