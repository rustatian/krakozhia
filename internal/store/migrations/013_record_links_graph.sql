CREATE INDEX IF NOT EXISTS record_links_source_idx
    ON record_links (source_kind, source_id);

CREATE INDEX IF NOT EXISTS record_links_relation_target_idx
    ON record_links (relation, target_kind, target_id);
