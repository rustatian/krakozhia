CREATE TABLE IF NOT EXISTS project_aliases (
    alias TEXT PRIMARY KEY,
    canonical TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (alias <> '' AND canonical <> '' AND alias <> canonical)
);

CREATE INDEX IF NOT EXISTS project_aliases_canonical_idx ON project_aliases (canonical);
