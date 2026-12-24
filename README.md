# krakozhia

[![CI](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml/badge.svg)](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml)
![Rust 2024](https://img.shields.io/badge/Rust-2024-000000?logo=rust&logoColor=white)

Self-hosted pre-push code review server with bounded multi-agent Temporal audits, database-backed review skills, a Rust `ratatui` terminal client (`ktui`) for Rex, and plain Markdown rules and skills under `kb/`. Runs as a 5-crate Rust workspace (`edition = "2024"`) deployed to the `wodka` Kubernetes cluster with Zot images, PostgreSQL 19, and one HTTP/JSON + SSE listener on port `8080`.

## Architecture

![Krakozhia system architecture](docs/diagrams/architecture.svg)

| Crate | Package / Binary | Purpose |
| :--- | :--- | :--- |
| `crates/api` | `krakozhia-api` (lib) | Shared `serde` DTOs, event envelopes, error types, URL normalization, review ID validation, and secret scanner |
| `crates/server` | `krakozhia-server` | `axum` HTTP/JSON + SSE server on `:8080`, stateless `rmcp` `/mcp` server, `sqlx` PostgreSQL store with `schema_migrations` migrator, Prometheus metrics, and bounded `temporalio-sdk` workflow worker |
| `crates/worker` | `krakozhia-worker` | Standalone `temporalio-sdk` activity worker for isolated `agy` and `codex` reviewer pods (`krakozhia-review-agy`, `krakozhia-review-codex`) |
| `crates/cli` | `krakozhia` | CLI for pushing review snapshots with deterministic `IMPACT.md` analysis, watching SSE events, triggering audits, checking health, and syncing review skills |
| `crates/ktui` | `ktui` | `ratatui` terminal workbench for Rex over HTTP/JSON and SSE |

## Interactive Code Reviews

`krakozhia` hosts interactive pre-push code reviews over plain HTTP/JSON and SSE with zero auth tokens on a private LAN endpoint (`https://kb.lab.rustatian.me`). Each audit runs a one-way multi-agent pipeline orchestrated on Temporal: `Gate -> Planner + Codex -> Specialists -> Synthesizer -> Main Agent Triage -> Human Fix Queue -> Approve`.

1. Run `krakozhia review push` on a feature branch to upload Git diffs, full before/after file snapshots, and a deterministic tree-sitter `IMPACT.md` graph into `review_files` and `review_revisions.impact_md` as a draft revision over HTTP/JSON (responses accept gzip compression, and the server decompresses gzip requests). Pass `--json` to read `affected_tests` in the JSON response, or run `krakozhia review impact [--json]` offline to inspect untouched callers and tests before pushing. Pass `--design-doc <file.md>` to store a secret-scanned inline design document in `reviews.design_doc_md`.
2. Call MCP `save_review_notes` to attach `summary_md` for `Base -> HEAD`, `step_summary_md` for `Rev N -> Rev N+1` on revision 2 and later, test results, optional inline `design_doc_md`, and an optional structured `diagram`. Promoting Revision 1 marks the revision ready, returns its `https://kb.lab.rustatian.me/reviews/<id>` link, and starts a bounded Temporal `ReviewAuditWorkflow` when `KRAKOZHIA_TEMPORAL_ADDRESS` is set. Promoting Revision 2 or later starts a delta audit against the latest audited prior revision when one exists. Pass `skip_audit: true` to opt out.
3. Run `krakozhia review watch --timeout 0 <id>` to receive AI triage wakeups, approved fix lists, and status changes over the SSE event stream.
4. Read findings with MCP `get_review_findings`, verify each claim against the real code, and submit a deduplicated triage shortlist via `triage_review_findings`. After you apply approved fixes, push revision N+1, call `save_review_notes` with `step_summary_md`, and call `mark_findings_fixed`.

Use `lazygit` or local git tools to view line-by-line diffs outside `ktui`.

The database uses 9 PostgreSQL 19 tables: `reviews`, `review_revisions`, `review_files`, `review_audits`, `review_audit_runs`, `review_findings`, `review_audit_prompt_history`, `review_skills`, and `review_skill_files`. `review_revisions.impact_md` stores optional impact context materialized as `IMPACT.md` inside worker snapshots. The migrator uses `schema_migrations` with a session-level `pg_advisory_lock`.

When `KRAKOZHIA_TEMPORAL_ADDRESS` is set on `krakozhia-server`, the server runs the `krakozhia-review-workflow` worker in-process. `ReviewAuditWorkflow` (`review-audit-{audit_id}`) exits immediately after finalization. Node retries run as a separate bounded `RetryAuditNodeWorkflow` (`review-audit-{audit_id}-retry`).

- **Stage 0 (Gate)**: The `gate` server activity counts non-doc changed files and lines, builds deterministic file bundles (`B1`, `B2`, ...), and matches database-backed review skills. Small diffs skip the planner and run `codex:full` and `agy:general` in parallel.
- **Stage 1 (Plan and Specialists)**: On larger diffs, `planner` runs in parallel with `codex:full` and selects 1 to 4 specialist lenses from the fixed 5-lens catalog (`agy:correctness-security`, `agy:standards-simplification`, `agy:tests-verification`, `agy:performance-systems`, `agy:infra-ops`), or falls back deterministically when planning fails.
- **Stage 2 (Verify and Synthesize)**: The `validate_anchors` server activity verifies anchors deterministically in Rust. When a finding reports a broken untouched file, it must anchor on the causing diff line inside `files/<path>` (`anchor_verified = true`) and cite the broken untouched `file:line` in `references[]`. When raw findings are non-zero and `agy` is enabled, `synthesizer` clusters duplicates (`duplicate_of_id`, `found_by_nodes`) and auto-dismisses unrecoverable or previously dismissed findings while preserving valid untouched-file regressions.
- **Isolated Kubernetes workers**: `krakozhia-worker` runs pinned `agy` (`1.6.1-5833254750781440`) and `codex` (`rust-v0.179.0`) CLIs inside `debian:bookworm-slim` containers as UID/GID `65532:65532` with `tini` as PID 1. Workers create isolated home directories under `--work-root`, symlink only required auth files, pass an allowlisted environment to child CLIs, sync back rotated auth files atomically, and materialize snapshots plus `IMPACT.md` from `GET /api/v1/audits/{audit_id}/context`. Workers receive no database DSN, API token, or GitHub token.
- **Graceful shutdown**: On `SIGTERM`, `krakozhia-server` and `krakozhia-worker` stop accepting new work and drain cleanly.

## Database-Backed Review Skills

Multi-file review skills live in PostgreSQL (`review_skills` and `review_skill_files`) so workers receive the exact skill set for each audit. Use `krakozhia skills sync` to validate `SKILL.md` YAML frontmatter, upload skill directories with optional per-skill `overlay_md`, and scope skills by project, language, path pattern, and lens. `GET /api/v1/audits/{audit_id}/context` returns only enabled skills matching the reviewed diff and lens. Workers cache synced skills on disk by SHA-256 content hash and remove stale directories after active workspaces close.

## Plain Markdown Rules and Skills (`kb/`)

Personal engineering rules and domain skills live as plain Git-tracked Markdown inside `kb/`:

- `kb/AGENTS.md`: compact always-on global rules (symlink to `~/.gemini/AGENTS.md`).
- `kb/rules/language-skills.md`: compact always-on rule for loading Rust, Go, and Swift skills and passing exact paths to subagents (symlink to `~/.gemini/config/rules/language-skills.md`).
- `kb/hooks/require-language-skills.py`: `PreToolUse` hook that blocks Rust, Go, and Swift edits until the required skills are loaded in the current context (symlink to `~/.gemini/config/hooks/require-language-skills.py`).
- `kb/skills/<name>/SKILL.md`: focused on-demand skills for Go, Rust/C, Python, Swift, docs/PR rules, Rapira, Redlamp, and RoadRunner (symlink into `~/.agents/skills/<name>`).
- `kb/overlays/<name>.md`: per-skill overlay notes appended to database-backed review skills during sync.
- `kb/sync-review-skills.sh`: POSIX shell script that deletes obsolete review skills and syncs 35 curated personal, domain, and Xcode review skills into PostgreSQL.
- `skills/krakozhia/SKILL.md`: lean MCP and CLI workflow skill for pre-push code reviews.

## Interfaces

All traffic uses one HTTP/JSON + SSE listener on container port `8080`, exposed over LAN TLS at `https://kb.lab.rustatian.me` with no auth tokens.

| Endpoint | Auth | Purpose |
| :--- | :--- | :--- |
| `https://kb.lab.rustatian.me/mcp` | None | Stateless Streamable HTTP MCP server exposing `save_review_notes`, `get_review`, `get_review_findings`, `triage_review_findings`, and `mark_findings_fixed` |
| `https://kb.lab.rustatian.me/api/v1/*` | None | REST JSON endpoints and SSE streams (`/api/v1/workspace/events`, `/api/v1/reviews/{id}/events`) for `ktui`, `krakozhia`, and `krakozhia-worker` |
| `https://kb.lab.rustatian.me/reviews/{id}` | None | Plain-text review link that prints `Open this review in Rex: ktui <id>` |
| `https://kb.lab.rustatian.me/healthz`, `/metrics` | None | Health probe and Prometheus metrics |

## Build, Install, and Test (`Makefile`)

Images build for `linux/amd64` on the `wodka` remote BuildKit builder and push to Zot (`registry.lab.rustatian.me/krakozhia/{server,worker-agy,worker-codex}:sha-<short>`). Only `krakozhia` and `ktui` install on macOS.

| Target | Purpose |
| :--- | :--- |
| `make build-push` | Build and push `server`, `worker-agy`, and `worker-codex` images to Zot via `docker buildx build --builder wodka --platform linux/amd64 --push` |
| `make install` | Install `krakozhia` (`crates/cli`) and `ktui` (`crates/ktui`) with `cargo install --path` |
| `make sync-skills` | Run `sh kb/sync-review-skills.sh` to sync the 35 review skills into PostgreSQL |
| `make test` | Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `kb/hooks` Python unit tests |

To run PostgreSQL integration tests locally, pass `KRAKOZHIA_TEST_DSN`:

```sh
env KRAKOZHIA_TEST_DSN=postgres://krakozhia:krakozhia@127.0.0.1:5433/krakozhia_test?sslmode=disable make test
```

## CLI and Client Configuration

`krakozhia` and `ktui` resolve the server URL in this order:

1. `--url` flag
2. `KRAKOZHIA_URL` environment variable
3. Config file (`KRAKOZHIA_CONFIG`, else `~/Library/Application Support/krakozhia/config.json`, else `~/.config/krakozhia/config.json`)
4. Default: `https://kb.lab.rustatian.me`

Both clients accept `https://` and `http://` base URLs and ignore legacy `token` and `grpc_url` keys in existing config files.

```json
{
  "url": "https://kb.lab.rustatian.me",
  "source_agent": "antigravity"
}
```

## Terminal UI (`ktui` for Rex)

`ktui` connects to HTTP/JSON and SSE endpoints at `https://kb.lab.rustatian.me`. It renders the review inbox and the review detail view with 3 tabs (`Graph`, `Findings`, and `Overview`) plus modal overlays. The Review Graph uses static edges without animated pulse arrows.

Key controls and live refresh behavior:

- Press `v` in the detail view to open the Revision Picker and inspect or jump to any revision.
- Press `r` on a failed retryable node in `Graph` to retry that node through `RetryAuditNodeWorkflow`.
- Live SSE streams refresh the inbox and detail views automatically when a review or revision arrives.
- When you pin the detail view to an older revision and a newer revision becomes ready, the header shows a `[new rN]` notice.

`ktui` integrates directly with Rex:

- Emits `OSC 7501` status sequences bounded to 4096 bytes for `idle`, `working`, `blocked`, `done`, `error`, and `clear` states.
- Captures and removes `OSC7577_TOKEN` from the process environment at single-threaded startup before creating threads or child processes, and emits signed `OSC 7577` resume records with `mac=<sha256>` appended last.
- Opens external URLs with `rex open` when `REX_BLOCK` is set, and falls back to `open` outside Rex.

```sh
cargo install --path crates/ktui
ktui --url https://kb.lab.rustatian.me
```

## CLI Reference

| Command | Purpose |
| :--- | :--- |
| `krakozhia [--url URL] help [command...]` | Show grouped CLI help or command details without requiring config |
| `krakozhia healthcheck [--url URL]` | Send a GET request to `--url` (or `<server>/healthz`) and exit `0` only on HTTP `200` |
| `krakozhia review <push\|impact\|list\|watch\|audit\|delete> [options]` | Push pre-push snapshots with `IMPACT.md` (optional `--design-doc <file.md>`), inspect impacted untouched callers and tests offline (`impact [--json]`), list reviews, watch live SSE events, trigger audits, or delete a review |
| `krakozhia skills <sync\|list\|show\|delete> [options]` | Validate and sync multi-file review skills to PostgreSQL with optional overlays and scope metadata, or list, inspect, and delete stored skills |

<details>
<summary><strong>Server environment variables (<code>krakozhia-server</code>)</strong></summary>

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `KRAKOZHIA_DB_DSN` | required | PostgreSQL connection string (direct session for `pg_advisory_lock`) |
| `KRAKOZHIA_LISTEN` | `127.0.0.1:8080` (`0.0.0.0:8080` in container) | HTTP listen address |
| `KRAKOZHIA_PUBLIC_URL` | `https://kb.lab.rustatian.me` | Canonical base URL for review links |
| `KRAKOZHIA_TEMPORAL_ADDRESS` | empty | Optional Temporal frontend `host:port` for bounded review audit workflows |
| `KRAKOZHIA_TEMPORAL_NAMESPACE` | `default` | Temporal namespace for review audit workflows |
| `KRAKOZHIA_TEMPORAL_TASK_QUEUE` | `krakozhia-review-workflow` | Temporal workflow task queue name |
| `KRAKOZHIA_TEMPORAL_UI_URL` | empty | Optional Temporal Web UI base URL for workflow deep links |

</details>

<details>
<summary><strong>Worker flags and environment variables (<code>krakozhia-worker</code>)</strong></summary>

| Flag / Variable | Default | Purpose |
| :--- | :--- | :--- |
| `--temporal-address` / `KRAKOZHIA_TEMPORAL_ADDRESS` | required | Temporal frontend `host:port` |
| `--temporal-namespace` / `KRAKOZHIA_TEMPORAL_NAMESPACE` | `default` | Temporal namespace |
| `--url` / `KRAKOZHIA_URL` | `https://kb.lab.rustatian.me` | Krakozhia HTTP server base URL |
| `--reviewer-queue-prefix` / `KRAKOZHIA_REVIEWER_QUEUE_PREFIX` | `krakozhia-review` | Prefix for reviewer activity queues (`<prefix>-agy`, `<prefix>-codex`) |
| `--reviewers` | `agy,codex` | Comma-separated reviewer backends (`agy`, `codex`, or `agy,codex`) |
| `--work-root` | `/work` | Root directory for isolated homes, skill cache, and materialized snapshots |
| `--agy-cmd`, `--agy-mode`, `--agy-concurrency` | `agy`, `plan`, `2` | `agy` executable path, mode flag, and activity concurrency |
| `--codex-cmd`, `--codex-concurrency` | `codex`, `1` | `codex` executable path and activity concurrency (keep `1` for `auth.json` rotation) |
| `AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX` | unset | Forwarded to `agy` when set |

</details>

## MCP Client Setup

All MCP clients connect to `https://kb.lab.rustatian.me/mcp` with no authorization header.

<details open>
<summary><strong>Claude Code</strong></summary>

```sh
claude mcp add --transport http --scope user krakozhia https://kb.lab.rustatian.me/mcp
```

</details>

<details>
<summary><strong>Antigravity / Gemini (<code>mcp_config.json</code>)</strong></summary>

```json
{
  "mcpServers": {
    "krakozhia": {
      "serverUrl": "https://kb.lab.rustatian.me/mcp"
    }
  }
}
```

</details>

<details>
<summary><strong>Codex (<code>~/.codex/config.toml</code>)</strong></summary>

```toml
[mcp_servers.krakozhia]
url = "https://kb.lab.rustatian.me/mcp"
```

</details>

<details>
<summary><strong>OpenCode (<code>opencode.json</code>)</strong></summary>

```json
{
  "mcp": {
    "krakozhia": {
      "type": "remote",
      "url": "https://kb.lab.rustatian.me/mcp"
    }
  }
}
```

</details>
