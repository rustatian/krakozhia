ALTER TABLE review_skills
    ADD COLUMN IF NOT EXISTS path_patterns TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS lenses TEXT[] NOT NULL DEFAULT '{}';

CREATE TABLE IF NOT EXISTS review_audit_prompt_history (
    id                    BIGSERIAL PRIMARY KEY,
    audit_id              TEXT NOT NULL REFERENCES review_audits(id) ON DELETE CASCADE,
    node_key              TEXT NOT NULL,
    attempt               INT NOT NULL DEFAULT 1 CHECK (attempt >= 1),
    phase                 TEXT NOT NULL CHECK (phase IN ('pass1', 'followup', 'planner', 'synthesizer')),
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
