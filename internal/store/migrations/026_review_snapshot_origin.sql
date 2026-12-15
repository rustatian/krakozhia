ALTER TABLE review_revisions
    ADD COLUMN IF NOT EXISTS snapshot_origin TEXT NOT NULL DEFAULT 'commit'
        CHECK (snapshot_origin IN ('commit', 'working_tree'));
