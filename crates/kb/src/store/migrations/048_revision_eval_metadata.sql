-- Persist per-revision RustFS snapshot link, diff counts, and Stage 0 gate metadata for replay evaluation.

ALTER TABLE kb_review_revisions
    ADD COLUMN IF NOT EXISTS snapshot_key TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS file_count INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS added_lines INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS deleted_lines INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS gate_json JSONB NULL;
