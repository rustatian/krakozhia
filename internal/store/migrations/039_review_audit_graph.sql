ALTER TABLE review_audits
    ADD COLUMN IF NOT EXISTS graph_edges_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    ADD COLUMN IF NOT EXISTS plan_json JSONB NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE review_audit_runs
    ADD COLUMN IF NOT EXISTS node_key TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS node_kind TEXT NOT NULL DEFAULT 'reviewer',
    ADD COLUMN IF NOT EXISTS label TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS model TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS reasoning_effort TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS focus_md TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS target_bundles TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS assigned_skills TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS raw_finding_count INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS skip_reason TEXT NOT NULL DEFAULT '';

UPDATE review_audit_runs SET node_key = reviewer WHERE node_key = '';
UPDATE review_audit_runs SET label = reviewer WHERE label = '';

ALTER TABLE review_audit_runs
    DROP CONSTRAINT IF EXISTS review_audit_runs_audit_id_reviewer_key,
    DROP CONSTRAINT IF EXISTS review_audit_runs_audit_id_node_key_key,
    DROP CONSTRAINT IF EXISTS review_audit_runs_status_check,
    DROP CONSTRAINT IF EXISTS review_audit_runs_node_key_check,
    DROP CONSTRAINT IF EXISTS review_audit_runs_node_kind_check,
    DROP CONSTRAINT IF EXISTS review_audit_runs_raw_finding_count_check;

ALTER TABLE review_audit_runs
    ADD CONSTRAINT review_audit_runs_audit_id_node_key_key UNIQUE (audit_id, node_key),
    ADD CONSTRAINT review_audit_runs_node_key_check CHECK (btrim(node_key) <> ''),
    ADD CONSTRAINT review_audit_runs_node_kind_check CHECK (
        node_kind IN ('gate', 'planner', 'reviewer', 'specialist', 'synthesizer')
    ),
    ADD CONSTRAINT review_audit_runs_status_check CHECK (
        status IN ('queued', 'running', 'completed', 'failed', 'cancelled', 'skipped')
    ),
    ADD CONSTRAINT review_audit_runs_raw_finding_count_check CHECK (raw_finding_count >= 0);

ALTER TABLE review_findings
    ADD COLUMN IF NOT EXISTS node_key TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS found_by_nodes TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS anchor_verified BOOLEAN;

UPDATE review_findings SET node_key = reviewer WHERE node_key = '';
