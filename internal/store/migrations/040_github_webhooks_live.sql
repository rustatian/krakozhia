CREATE TABLE IF NOT EXISTS github_installations (
    id              BIGINT PRIMARY KEY,
    account_login   TEXT NOT NULL,
    account_type    TEXT NOT NULL CHECK (account_type IN ('Organization', 'User')),
    suspended_at    TIMESTAMPTZ,
    removed_at      TIMESTAMPTZ,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS github_webhook_deliveries (
    delivery_id     TEXT PRIMARY KEY,
    event           TEXT NOT NULL,
    action          TEXT NOT NULL DEFAULT '',
    repo_full_name  TEXT NOT NULL DEFAULT '',
    received_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    processed_at    TIMESTAMPTZ,
    error_text      TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS github_webhook_deliveries_received_idx
    ON github_webhook_deliveries (received_at DESC);

ALTER TABLE github_repos
    ADD COLUMN IF NOT EXISTS installation_id    BIGINT REFERENCES github_installations (id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS default_branch     TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS html_url           TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS visibility         TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS topics             TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS primary_language   TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS stargazers_count   INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS forks_count        INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS open_issues_count  INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS open_prs_count     INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS latest_release_tag TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS latest_release_at  TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS last_webhook_at    TIMESTAMPTZ;

ALTER TABLE github_items
    ADD COLUMN IF NOT EXISTS author_login         TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS assignees            TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS requested_reviewers  TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS is_draft             BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS head_ref             TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS head_sha             TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS base_ref             TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS base_sha             TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS additions            INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS deletions            INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS changed_files        INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS mergeable_state      TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS review_decision      TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS checks_state         TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS checks_passed        INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS checks_failed        INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS checks_pending       INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS comment_count        INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS closed_at            TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS merged_at            TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS github_items_repo_head_sha_idx
    ON github_items (repo_full_name, head_sha)
    WHERE kind = 'pr' AND head_sha <> '';
CREATE INDEX IF NOT EXISTS github_items_kind_state_updated_idx
    ON github_items (kind, state, github_updated_at DESC);

CREATE TABLE IF NOT EXISTS github_comments (
    id                  TEXT PRIMARY KEY,
    item_id             TEXT NOT NULL REFERENCES github_items (id) ON DELETE CASCADE,
    repo_full_name      TEXT NOT NULL REFERENCES github_repos (full_name) ON DELETE CASCADE,
    comment_kind        TEXT NOT NULL CHECK (comment_kind IN ('issue', 'review', 'review_inline', 'discussion')),
    github_id           BIGINT NOT NULL,
    thread_id           TEXT NOT NULL DEFAULT '',
    in_reply_to_id      BIGINT,
    author_login        TEXT NOT NULL DEFAULT '',
    author_association  TEXT NOT NULL DEFAULT '',
    body                TEXT NOT NULL DEFAULT '',
    review_state        TEXT NOT NULL DEFAULT '',
    path                TEXT NOT NULL DEFAULT '',
    line                INTEGER,
    side                TEXT NOT NULL DEFAULT '',
    diff_hunk           TEXT NOT NULL DEFAULT '',
    commit_sha          TEXT NOT NULL DEFAULT '',
    is_resolved         BOOLEAN NOT NULL DEFAULT false,
    url                 TEXT NOT NULL DEFAULT '',
    github_created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    github_updated_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    tsv_en              TSVECTOR GENERATED ALWAYS AS (to_tsvector('english', body)) STORED,
    tsv_simple          TSVECTOR GENERATED ALWAYS AS (to_tsvector('simple', body)) STORED
);
CREATE INDEX IF NOT EXISTS github_comments_item_created_idx
    ON github_comments (item_id, github_created_at ASC, id ASC);
CREATE INDEX IF NOT EXISTS github_comments_thread_id_idx
    ON github_comments (thread_id) WHERE thread_id <> '';
CREATE INDEX IF NOT EXISTS github_comments_tsv_en_idx
    ON github_comments USING gin (tsv_en);
CREATE INDEX IF NOT EXISTS github_comments_tsv_simple_idx
    ON github_comments USING gin (tsv_simple);

CREATE TABLE IF NOT EXISTS github_check_runs (
    id              TEXT PRIMARY KEY,
    repo_full_name  TEXT NOT NULL REFERENCES github_repos (full_name) ON DELETE CASCADE,
    head_sha        TEXT NOT NULL,
    source_kind     TEXT NOT NULL CHECK (source_kind IN ('check_run', 'commit_status')),
    name            TEXT NOT NULL,
    app_name        TEXT NOT NULL DEFAULT '',
    status          TEXT NOT NULL,
    conclusion      TEXT NOT NULL DEFAULT '',
    details_url     TEXT NOT NULL DEFAULT '',
    summary         TEXT NOT NULL DEFAULT '',
    started_at      TIMESTAMPTZ,
    completed_at    TIMESTAMPTZ,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS github_check_runs_repo_sha_idx
    ON github_check_runs (repo_full_name, head_sha);
