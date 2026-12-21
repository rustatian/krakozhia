CREATE TABLE IF NOT EXISTS review_skills (
    name         TEXT PRIMARY KEY,
    description  TEXT NOT NULL,
    project      TEXT NOT NULL DEFAULT '',
    languages    TEXT[] NOT NULL DEFAULT '{}',
    overlay_md   TEXT NOT NULL DEFAULT '',
    content_hash TEXT NOT NULL,
    enabled      BOOLEAN NOT NULL DEFAULT TRUE,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (btrim(name) <> ''),
    CHECK (btrim(description) <> ''),
    CHECK (btrim(content_hash) <> '')
);

CREATE INDEX IF NOT EXISTS review_skills_project_idx
    ON review_skills (project)
    WHERE enabled = TRUE;

CREATE INDEX IF NOT EXISTS review_skills_languages_gin_idx
    ON review_skills USING GIN (languages)
    WHERE enabled = TRUE;

CREATE TABLE IF NOT EXISTS review_skill_files (
    skill_name TEXT NOT NULL REFERENCES review_skills(name) ON DELETE CASCADE,
    rel_path   TEXT NOT NULL,
    content    BYTEA NOT NULL,
    executable BOOLEAN NOT NULL DEFAULT FALSE,
    sha256     TEXT NOT NULL,
    PRIMARY KEY (skill_name, rel_path),
    CHECK (btrim(rel_path) <> ''),
    CHECK (btrim(sha256) <> '')
);
