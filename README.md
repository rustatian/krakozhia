# krakozhia

[![CI](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml/badge.svg)](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml)
![Go 1.27](https://img.shields.io/badge/Go-1.27-00ADD8?logo=go&logoColor=white)

Self-hosted local pre-push code review server with durable multi-agent Temporal audits, database-backed review skills, a Rust `ratatui` terminal client (`krakozhia-tui`) for Rex, and plain Markdown rules and skills under `kb/`. Backed by stock PostgreSQL 19 with no extensions required.

## Architecture

![Krakozhia system architecture](docs/diagrams/architecture.svg)

## Interactive Code Reviews

`krakozhia` hosts interactive pre-push code reviews on localhost with a one-way multi-agent audit pipeline orchestrated on Temporal: `Gate -> Planner + Codex -> Specialists -> Synthesizer -> Main Agent Triage -> Human Fix Queue -> Approve`.

1. Run `krakozhia review push` on a feature branch to upload Git diffs and full before/after file snapshots into `review_files` as a draft revision over plaintext gRPC with gzip compression. Pass `--design-doc <file.md>` to store a secret-scanned inline design document in `reviews.design_doc_md`.
2. Call MCP `save_review_notes` to attach `summary_md` for `Base -> HEAD`, `step_summary_md` for `Rev N -> Rev N+1` on revision 2 and later, test results, optional inline `design_doc_md`, and an optional structured `diagram`. Promoting Revision 1 marks the revision ready, returns its `http://127.0.0.1:8080/reviews/<id>` link, and starts a full Temporal `ReviewAuditWorkflow` when `KRAKOZHIA_TEMPORAL_ADDRESS` is set. Promoting Revision 2 or later starts a delta audit against the latest audited prior revision when one exists. Pass `skip_audit: true` to opt out.
3. Run `krakozhia review watch --timeout 0 <id>` to receive AI triage wakeups, approved fix lists, and status changes over the gRPC event stream.
4. Read findings with MCP `get_review_findings`, verify each claim against the real code, and submit a deduplicated triage shortlist via `triage_review_findings`. After you apply approved fixes, push revision N+1, call `save_review_notes` with `step_summary_md`, and call `mark_findings_fixed`.

Use `lazygit` or local git tools to view line-by-line diffs outside the TUI.

The database uses 9 PostgreSQL 19 tables: `reviews`, `review_revisions`, `review_files`, `review_audits`, `review_audit_runs`, `review_findings`, `review_audit_prompt_history`, `review_skills`, and `review_skill_files`. `review_files` stores diffs and full-file snapshots for `agy` and `codex` audits.

When `KRAKOZHIA_TEMPORAL_ADDRESS` and `KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER=true` are set on `krakozhia serve`, the server runs the pure-Go `krakozhia-review-workflow` worker in-process using direct service callbacks. Standalone workers run `krakozhia review worker --workflow-worker=false --reviewers agy,codex` and poll only their assigned activity queues. Each audit runs a multi-stage Review Graph stored in `review_audit_runs`, `review_audits.graph_edges_json`, and `review_findings`.

- **Stage 0 (Gate)**: `PlanAuditGate` runs inside `krakozhia serve` to count non-doc changed files and lines and build deterministic file bundles (`B1`, `B2`, ...). Small diffs (`non_doc_files <= 2` and `changed_lines <= 60`) skip the planner and run `codex:full` and `agy:general` in parallel.
- **Stage 1 (Plan and Specialists)**: On larger diffs, the `planner` node runs in parallel with `codex:full`. It selects 1 to 4 specialist lenses from the fixed 5-lens catalog (`agy:correctness-security`, `agy:standards-simplification`, `agy:tests-verification`, `agy:performance-systems`, `agy:infra-ops`) or falls back deterministically when planning fails.
- **Stage 2 (Verify and Synthesize)**: `ValidateAuditAnchors` checks line anchors deterministically in Go. When raw findings are non-zero, `SynthesizeAudit` clusters duplicates (`duplicate_of_id`, `found_by_nodes`) and auto-dismisses unrecoverable or previously dismissed findings while keeping raw rows.
- **Isolated local workers**: `krakozhia review worker` runs native `agy` and `codex` CLIs in isolated read-only mode. `PrepareIsolatedReviewerEnv` creates an isolated home directory under `--work-root` and symlinks only the host auth files required for CLI authentication. `codex exec` and `codex exec resume` pass `--ignore-user-config` and `--ignore-rules`. Child CLIs run with an allowlisted environment (`internal/workerenv`). Pass repeatable `--repo-map project=/abs/path` or `--repo-root /abs/dir` flags to expose local read-only checkouts at `<dir>/<project>`. When no local checkout matches, workers use the materialized diff snapshot.
- **Graceful shutdown**: On `SIGTERM`, activity workers stop polling new tasks immediately and drain in-flight CLI turns for up to 30 minutes while explicit Temporal cancellations remain immediate.

## Database-Backed Review Skills

Multi-file review skills live in PostgreSQL (`review_skills` and `review_skill_files`) so workers receive the exact skill set for each audit. Use `krakozhia skills sync` to validate `SKILL.md` YAML frontmatter, upload skill directories with optional per-skill `overlay_md`, and scope skills by project, language, path pattern, and lens. `ReviewService.GetReviewAuditContext` returns only enabled skills matching the reviewed diff and lens. Workers cache synced skills on disk by SHA-256 content hash via `internal/workerskills`, release stale directories after active workspaces close, and give database skills precedence over local host skills.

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

All local listeners bind to `127.0.0.1` with no authentication and no TLS.

| Endpoint | Auth | Purpose |
| :--- | :--- | :--- |
| `http://127.0.0.1:8080/mcp` | None | Streamable HTTP MCP server exposing the 5 code review and audit tools (`save_review_notes`, `get_review`, `get_review_findings`, `triage_review_findings`, `mark_findings_fixed`) |
| `grpc://127.0.0.1:9090` (`krakozhia.v1.*`) | None | Plaintext HTTP/2 gRPC server for `krakozhia-tui`, the CLI binary, and workers (`OpsService`, `WorkspaceService`, `ReviewService`), generated from `proto/krakozhia/v1/` and canonical Buf image `proto/krakozhia.binpb` |
| `grpc://127.0.0.1:9090` (`grpc.health.v1.Health`) | None | Standard gRPC health checks |
| `http://127.0.0.1:8080/reviews/{id}` | None | Plain-text review link that prints `Open this review in Rex: krakozhia-tui <id>` |
| `http://127.0.0.1:8080/healthz`, `/metrics` | None | Health probes and Prometheus metrics |

## Quick Start

### Local Stack (Docker Compose and Makefile)

Start PostgreSQL 19, Temporal, and `krakozhia` with Docker Compose (`compose.yaml`) and the root `Makefile`. All published ports bind only to `127.0.0.1`: PostgreSQL on `5433` (override with `KRAKOZHIA_PG_PORT`), Temporal gRPC on `7233`, Temporal Web UI on `8233`, HTTP on `8080`, and plaintext gRPC on `9090`.

```sh
make deploy
```

| Target | Purpose |
| :--- | :--- |
| `make deploy` | Start PostgreSQL 19, Temporal, and `krakozhia`, wait for `/healthz`, run `go install .`, sync 35 skills, and run `cargo install --path tui` |
| `make redeploy` | Rebuild and restart only `krakozhia`, wait for `/healthz`, reinstall `krakozhia`, sync skills, and reinstall `krakozhia-tui` |
| `make up` | Build and start all Compose services in the background |
| `make sync-skills` | Run `sh kb/sync-review-skills.sh` to sync the 35 review skills into PostgreSQL |
| `make workers` | Run `sh scripts/start-workers.sh` for isolated native `agy` and `codex` workers |
| `make tui` | Launch `krakozhia-tui` |
| `make down` | Stop and remove Compose containers |
| `make logs` | Follow Compose service logs |
| `make test` | Run Go vet and race tests, Rust fmt/clippy/test for `tui/`, and Python hook unit tests |

To expose local read-only repositories to `make workers`, set `KRAKOZHIA_REPO_ROOTS` as a colon-separated list of base directories. Set `KRAKOZHIA_WORK_ROOT` to override the default `${XDG_STATE_HOME:-$HOME/.local/state}/krakozhia/worker` work root.

```sh
env KRAKOZHIA_REPO_ROOTS=/path/to/repos make workers
```

### CLI

Install the CLI binary into your default `GOBIN`:

```sh
go install .
```

The CLI uses `http://127.0.0.1:8080` and `grpc://127.0.0.1:9090` with no configuration file required. To override defaults, create `~/Library/Application Support/krakozhia/config.json` on macOS or `~/.config/krakozhia/config.json` on Linux (or set `KRAKOZHIA_CONFIG`):

```json
{
  "url": "http://127.0.0.1:8080",
  "grpc_url": "grpc://127.0.0.1:9090",
  "source_agent": "antigravity"
}
```

`grpc_url` (or `KRAKOZHIA_GRPC_URL`) is optional and defaults to `grpc://127.0.0.1:9090`. The CLI and TUI ignore unknown legacy keys such as `token` in existing config files.

### Terminal UI (`krakozhia-tui` for Rex)

The Rust `ratatui` client in `tui/` connects to plaintext gRPC at `grpc://127.0.0.1:9090`. It renders the review inbox and the review detail view with 3 tabs (`Graph`, `Findings`, and `Overview`) plus modal overlays. Use `lazygit` or local git tools for line-by-line diffs outside the TUI.

Key TUI controls and live refresh behavior:

- Press `v` in the detail view to open the Revision Picker and inspect or jump to any revision.
- Press `r` on a failed retryable node in `Graph` to retry that node.
- The TUI refreshes automatically when a new revision or a brand-new review is pushed.
- When a brand-new review arrives while you view `Graph` with no active audit, the TUI switches to the new review automatically. In other detail views, it shows a toast notification.
- When you pin the detail view to an older revision and a newer revision becomes ready, the header shows a `[new rN]` notice.

`krakozhia-tui` integrates directly with Rex:

- Emits `OSC 7501` status sequences bounded to 4096 bytes for `idle`, `working`, `blocked`, `done`, `error`, and `clear` states.
- Captures and removes `OSC7577_TOKEN` from the process environment at single-threaded startup before spawning threads or child processes, and emits signed `OSC 7577` resume records with `mac=<sha256>` appended last.
- Opens external URLs with `rex open` when `REX_BLOCK` is set, and falls back to `open` outside Rex.

Install, run, and check the TUI:

```sh
cargo install --path tui
krakozhia-tui --grpc-url grpc://127.0.0.1:9090
cargo fmt --manifest-path tui/Cargo.toml --check
cargo clippy --manifest-path tui/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path tui/Cargo.toml
```

## CLI Reference

| Command | Purpose |
| :--- | :--- |
| `krakozhia help [command...] [--all]` | Show grouped CLI help, command details, or the full command and flag reference without requiring config |
| `krakozhia serve` | Run the plaintext gRPC server (`127.0.0.1:9090`), HTTP MCP/review-link/health/metrics server (`127.0.0.1:8080`), and optional in-process review workflow worker |
| `krakozhia healthcheck [--url URL]` | Send a GET request to `--url` (default `http://127.0.0.1:8080/healthz`) and exit `0` only on HTTP `200` |
| `krakozhia review <push\|list\|watch\|audit\|worker\|delete> [options]` | Push pre-push snapshots (optional `--design-doc <file.md>`), list reviews, wait for live gRPC events, trigger audits, run the isolated Temporal reviewer worker, or delete a review |
| `krakozhia skills <sync\|list\|show\|delete> [options]` | Validate and sync multi-file review skills to PostgreSQL with optional overlays and scope metadata, or list, inspect, and delete stored skills |

<details>
<summary><strong>Server environment variables (<code>krakozhia serve</code>)</strong></summary>

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `KRAKOZHIA_DB_DSN` | required | PostgreSQL connection string |
| `KRAKOZHIA_LISTEN` | `127.0.0.1:8080` | HTTP listen address |
| `KRAKOZHIA_GRPC_LISTEN` | `127.0.0.1:9090` | Plaintext gRPC listen address |
| `KRAKOZHIA_PUBLIC_URL` | `http://127.0.0.1:8080` | Canonical base URL for review links (accepts `http`, `https`, or `krakozhia://` URLs) |
| `KRAKOZHIA_TEMPORAL_ADDRESS` | empty | Optional Temporal frontend `host:port` for durable multi-agent code review workflows |
| `KRAKOZHIA_TEMPORAL_NAMESPACE` | `default` | Temporal namespace for review audit workflows |
| `KRAKOZHIA_TEMPORAL_TASK_QUEUE` | `krakozhia-review-workflow` | Temporal workflow task queue name |
| `KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER` | `false` | Run the pure-Go `krakozhia-review-workflow` worker in-process (`true` or `false`; requires `KRAKOZHIA_TEMPORAL_ADDRESS`) |
| `KRAKOZHIA_TEMPORAL_UI_URL` | empty | Optional Temporal Web UI base URL for workflow deep links |

</details>

## MCP Client Setup

All local MCP clients connect to `http://127.0.0.1:8080/mcp` with no authorization header.

<details open>
<summary><strong>Claude Code</strong></summary>

```sh
claude mcp add --transport http --scope user krakozhia http://127.0.0.1:8080/mcp
```

</details>

<details>
<summary><strong>Antigravity / Gemini (<code>mcp_config.json</code>)</strong></summary>

```json
{
  "mcpServers": {
    "krakozhia": {
      "serverUrl": "http://127.0.0.1:8080/mcp"
    }
  }
}
```

</details>

<details>
<summary><strong>Codex (<code>~/.codex/config.toml</code>)</strong></summary>

```toml
[mcp_servers.krakozhia]
url = "http://127.0.0.1:8080/mcp"
```

</details>

<details>
<summary><strong>OpenCode (<code>opencode.json</code>)</strong></summary>

```json
{
  "mcp": {
    "krakozhia": {
      "type": "remote",
      "url": "http://127.0.0.1:8080/mcp"
    }
  }
}
```

</details>
