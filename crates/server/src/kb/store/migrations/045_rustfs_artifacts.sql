-- Move skill bundles, prompt archives, and plans to RustFS and persist audit reviewer_scope.

ALTER TABLE review_audits
    ADD COLUMN IF NOT EXISTS reviewer_scope TEXT NOT NULL DEFAULT 'both';

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'review_audits_reviewer_scope_check'
    ) THEN
        ALTER TABLE review_audits
            ADD CONSTRAINT review_audits_reviewer_scope_check
            CHECK (reviewer_scope IN ('both', 'agy_only', 'codex_only'));
    END IF;
END $$;

WITH scope_flags AS (
    SELECT
        audit_id,
        BOOL_OR(node_key = 'codex:full' OR node_key = 'codex' OR node_key LIKE 'codex:%') AS has_codex,
        BOOL_OR(node_key = 'planner' OR node_key = 'agy' OR node_key LIKE 'agy:%') AS has_agy
    FROM review_audit_runs
    WHERE node_key <> 'synthesizer'
    GROUP BY audit_id
)
UPDATE review_audits a
SET reviewer_scope = CASE
    WHEN s.has_codex AND NOT s.has_agy THEN 'codex_only'
    WHEN s.has_agy AND NOT s.has_codex THEN 'agy_only'
    ELSE 'both'
END
FROM scope_flags s
WHERE a.id = s.audit_id;

ALTER TABLE review_audits DROP COLUMN IF EXISTS plan_json;
ALTER TABLE review_audit_runs DROP COLUMN IF EXISTS prompt_md;
ALTER TABLE review_audit_runs DROP COLUMN IF EXISTS injected_context_json;

ALTER TABLE review_audit_prompt_history ALTER COLUMN prompt_md SET DEFAULT '';
ALTER TABLE review_audit_prompt_history
    ADD COLUMN IF NOT EXISTS artifact_key TEXT NOT NULL DEFAULT '';

ALTER TABLE review_skills
    ADD COLUMN IF NOT EXISTS artifact_key TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS file_count INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_bytes BIGINT NOT NULL DEFAULT 0;

DELETE FROM review_skills;
DROP TABLE IF EXISTS review_skill_files;
