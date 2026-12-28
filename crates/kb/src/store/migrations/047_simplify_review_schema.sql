-- Remove unused review status, snapshot_origin, depth, and dispute fields from review history tables.

UPDATE kb_reviews
SET status = 'open'
WHERE status = 'changes_requested';

DO $$
DECLARE
    constraint_name TEXT;
BEGIN
    FOR constraint_name IN
        SELECT c.conname
        FROM pg_constraint c
        JOIN pg_class t ON t.oid = c.conrelid
        JOIN pg_namespace n ON n.oid = t.relnamespace
        WHERE n.nspname = current_schema()
          AND t.relname = 'kb_reviews'
          AND c.contype = 'c'
          AND pg_get_constraintdef(c.oid) LIKE '%status%'
    LOOP
        EXECUTE format('ALTER TABLE kb_reviews DROP CONSTRAINT %I', constraint_name);
    END LOOP;
END $$;

ALTER TABLE kb_reviews
    ADD CONSTRAINT kb_reviews_status_check
    CHECK (status IN ('open', 'approved'));

ALTER TABLE kb_reviews
    DROP COLUMN IF EXISTS depth;

ALTER TABLE kb_review_revisions
    DROP COLUMN IF EXISTS snapshot_origin,
    DROP COLUMN IF EXISTS depth;

ALTER TABLE kb_review_audits
    DROP COLUMN IF EXISTS depth;

UPDATE kb_review_findings
SET verification_status = 'verified'
WHERE verification_status = 'disputed';

DO $$
DECLARE
    constraint_name TEXT;
BEGIN
    FOR constraint_name IN
        SELECT c.conname
        FROM pg_constraint c
        JOIN pg_class t ON t.oid = c.conrelid
        JOIN pg_namespace n ON n.oid = t.relnamespace
        WHERE n.nspname = current_schema()
          AND t.relname = 'kb_review_findings'
          AND c.contype = 'c'
          AND pg_get_constraintdef(c.oid) LIKE '%verification_status%'
    LOOP
        EXECUTE format('ALTER TABLE kb_review_findings DROP CONSTRAINT %I', constraint_name);
    END LOOP;
END $$;

ALTER TABLE kb_review_findings
    ADD CONSTRAINT kb_review_findings_verification_status_check
    CHECK (verification_status IN (
        'pending',
        'verified',
        'verifier_dismissed',
        'unverified',
        'human_dismissed'
    ));

DROP INDEX IF EXISTS kb_review_findings_tsv_gin_idx;

ALTER TABLE kb_review_findings
    DROP COLUMN IF EXISTS tsv,
    DROP COLUMN IF EXISTS dispute_note;

ALTER TABLE kb_review_findings
    ADD COLUMN tsv tsvector GENERATED ALWAYS AS (
        setweight(to_tsvector('english', title || ' ' || file_path), 'A')
        || setweight(to_tsvector('english', verifier_note), 'B')
        || setweight(to_tsvector('english', body_md || ' ' || trigger_md), 'C')
    ) STORED;

CREATE INDEX IF NOT EXISTS kb_review_findings_tsv_gin_idx
    ON kb_review_findings USING gin (tsv);
