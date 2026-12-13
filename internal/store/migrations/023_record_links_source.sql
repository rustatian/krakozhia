ALTER TABLE record_links
    ADD COLUMN IF NOT EXISTS source TEXT NOT NULL DEFAULT 'manual';

CREATE INDEX IF NOT EXISTS record_links_source_auto_idx
    ON record_links (source_kind, source_id)
    WHERE source = 'auto';
