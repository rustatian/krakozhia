-- Normalize legacy rows before tightening constraints.
UPDATE review_audits
SET status = 'awaiting_triage'
WHERE status = 'rebuttal_running';

UPDATE review_findings
SET triage_status = 'pending'
WHERE triage_status = 'disputed';

DELETE FROM review_audit_prompt_history
WHERE phase = 'followup';

-- Drop FK columns before dropping review_finding_messages.
ALTER TABLE review_audit_prompt_history
    DROP COLUMN IF EXISTS finding_id,
    DROP COLUMN IF EXISTS message_id;

DROP TABLE IF EXISTS review_comments, review_finding_messages;

ALTER TABLE review_revisions
    DROP COLUMN IF EXISTS reading_order;

ALTER TABLE review_files
    DROP COLUMN IF EXISTS viewed;

ALTER TABLE review_findings
    DROP COLUMN IF EXISTS main_agent_rebuttals;

ALTER TABLE review_audits DROP CONSTRAINT IF EXISTS review_audits_status_check;
ALTER TABLE review_audits ADD CONSTRAINT review_audits_status_check CHECK (status IN (
    'queued',
    'reviewing',
    'awaiting_triage',
    'awaiting_human',
    'fixes_approved',
    'completed',
    'failed',
    'cancelled'
));

ALTER TABLE review_findings DROP CONSTRAINT IF EXISTS review_findings_triage_status_check;
ALTER TABLE review_findings ADD CONSTRAINT review_findings_triage_status_check CHECK (
    triage_status IN ('pending', 'confirmed', 'dismissed')
);

ALTER TABLE review_audit_prompt_history DROP CONSTRAINT IF EXISTS review_audit_prompt_history_phase_check;
ALTER TABLE review_audit_prompt_history ADD CONSTRAINT review_audit_prompt_history_phase_check CHECK (
    phase IN ('pass1', 'planner', 'synthesizer')
);
