# krakozhia

[![CI](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml/badge.svg)](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml)
![Go 1.27](https://img.shields.io/badge/Go-1.27-00ADD8?logo=go&logoColor=white)

Self-hosted pre-push code review server with durable multi-agent Temporal audits, database-backed review skills, a native macOS GPUI workbench, and plain Markdown rules and skills under `kb/`. Backed by stock PostgreSQL 19 with no extensions required.

## Architecture

![Krakozhia system architecture](docs/diagrams/architecture.svg)

## Interactive Code Reviews

`krakozhia` hosts interactive pre-push code reviews with durable multi-agent audits orchestrated on Temporal.

1. Run `krakozhia review push` on a feature branch to upload Git diffs and full before/after file snapshots as a draft revision over gRPC with gzip compression. Pass `--design-doc <file.md>` to store a secret-scanned inline design document in `reviews.design_doc_md`.
2. Call MCP `save_review_notes` to attach `summary_md` for `Base -> HEAD`, `step_summary_md` for `Rev N -> Rev N+1` on revision 2 and later, test results, file reading order, optional inline `design_doc_md`, and an optional structured `diagram`. Promoting Revision 1 marks the revision ready, returns its `krakozhia://reviews/<id>` deep link, and starts a full Temporal `ReviewAuditWorkflow` when `KRAKOZHIA_TEMPORAL_ADDRESS` is configured. Promoting Revision 2 or later starts a delta audit against the latest audited prior revision when one exists; pass `skip_audit: true` to opt out.
3. Run `krakozhia review watch --timeout 0 <id>` to receive live human comments, AI triage wakeups, approved fix lists, and status changes over the gRPC event stream.
4. Read findings with MCP `get_review_findings`, challenge weak findings with up to 1 rebuttal round via `challenge_review_finding`, and submit a deduplicated triage shortlist via `triage_review_findings`. After applying approved fixes, push revision N+1, call `save_review_notes` with `step_summary_md`, call `mark_findings_fixed`, and reply with `reply_review_comment`.

When `KRAKOZHIA_TEMPORAL_ADDRESS` and `KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER=true` are set on `krakozhia serve`, the server runs the pure-Go `krakozhia-review-workflow` worker in-process using direct service callbacks. Standalone worker pods run `krakozhia review worker --workflow-worker=false --reviewers agy` or `krakozhia review worker --workflow-worker=false --reviewers codex` and poll only their assigned activity queue. Each audit executes a multi-stage Review Graph stored in `review_audit_runs`, `review_audits.graph_edges_json`, and `review_findings`.

- **Stage 0 (Gate)**: `PlanAuditGate` runs inside `krakozhia serve` to count non-doc changed files and lines and build deterministic file bundles (`B1`, `B2`, ...). Small diffs (`non_doc_files <= 2` and `changed_lines <= 60`) skip the planner and run `codex:full` and `agy:general` in parallel.
- **Stage 1 (Plan and Specialists)**: On larger diffs, the `planner` node runs in parallel with `codex:full`. It selects 1 to 4 specialist lenses from the fixed 5-lens catalog (`agy:correctness-security`, `agy:standards-simplification`, `agy:tests-verification`, `agy:performance-systems`, `agy:infra-ops`) or falls back deterministically if planning fails.
- **Stage 2 (Verify and Synthesize)**: `ValidateAuditAnchors` checks line anchors deterministically in Go. When raw findings are non-zero, `SynthesizeAudit` clusters duplicates (`duplicate_of_id`, `found_by_nodes`) and auto-dismisses unrecoverable or previously dismissed findings while keeping raw rows.
- **Optional base overlay**: When no local `--repo-map` checkout is provided and `git` is installed, `krakozhia review worker` shallow-fetches the revision `base_sha` from GitHub in the Go parent process using a temporary `GIT_ASKPASS` helper (`KRAKOZHIA_WORKER_GITHUB_TOKEN` or `KRAKOZHIA_WORKER_GITHUB_TOKENS`), strips `.git/`, and overlays snapshot files into a read-only workspace directory. Child CLIs run with an allowlisted environment (`internal/workerenv`) so GitHub tokens and host credentials never reach child processes.
- **Graceful shutdown**: On `SIGTERM`, activity workers stop polling new tasks immediately and drain in-flight CLI turns for up to 30 minutes while keeping explicit Temporal cancellations immediate.

## Database-Backed Review Skills

Multi-file review skills live in PostgreSQL (`review_skills` and `review_skill_files`) so remote workers receive the exact skill set for each audit. Use `krakozhia skills sync` to validate `SKILL.md` YAML frontmatter, upload skill directories with optional per-skill `overlay_md`, and scope skills by project, language, path pattern, and lens. `ReviewService.GetReviewAuditContext` returns only enabled skills matching the reviewed diff and lens. Workers cache synced skills on disk by SHA-256 content hash via `internal/workerskills`, release stale directories after active workspaces close, and give database skills precedence over local host skills.

## Plain Markdown Rules and Skills (`kb/`)

Personal engineering rules and domain skills live as plain Git-tracked Markdown inside `kb/` instead of a database:

- `kb/AGENTS.md`: compact always-on global rules (symlink to `~/.gemini/AGENTS.md`).
- `kb/rules/language-skills.md`: compact always-on rule for loading Rust, Go, and Swift skills and passing exact paths to subagents (symlink to `~/.gemini/config/rules/language-skills.md`).
- `kb/hooks/require-language-skills.py`: `PreToolUse` hook that blocks Rust, Go, and Swift edits until the required skills are loaded in the current context (symlink to `~/.gemini/config/hooks/require-language-skills.py`).
- `kb/skills/<name>/SKILL.md`: focused on-demand skills for Go, Rust/C, Python, Swift, docs/PR rules, Rapira, Redlamp, and RoadRunner (symlink into `~/.agents/skills/<name>`).
- `kb/overlays/<name>.md`: per-skill overlay notes appended to database-backed review skills during sync.
- `kb/sync-review-skills.sh`: POSIX shell script that deletes obsolete review skills and syncs curated personal, domain, and Xcode review skills into PostgreSQL.
- `skills/krakozhia/SKILL.md`: lean MCP and CLI workflow skill for pre-push code reviews.

## Interfaces

| Endpoint | Auth | Purpose |
| :--- | :--- | :--- |
| `/mcp` | Bearer token | Streamable HTTP MCP server exposing the 8 code review and audit tools (`save_review_notes`, `get_review`, `get_review_comments`, `reply_review_comment`, `get_review_findings`, `challenge_review_finding`, `triage_review_findings`, `mark_findings_fixed`) |
| gRPC `:9090` (`krakozhia.v1.*`) | Bearer token (`authorization` metadata) | HTTP/2 gRPC server for the macOS GPUI desktop app, CLI binary, and workers (`OpsService`, `WorkspaceService`, `ReviewService`), generated from `proto/krakozhia/v1/` and canonical Buf image `proto/krakozhia.binpb` |
| gRPC `:9091` (optional internal) | Bearer token (`authorization` metadata) | Optional plaintext ClusterIP-only gRPC listener (`KRAKOZHIA_GRPC_INTERNAL_LISTEN`) for in-cluster workers; exposes the same `krakozhia.v1.*` services and unauthenticated `grpc.health.v1.Health` |
| gRPC `:9090` (`grpc.health.v1.Health`) | None | Unauthenticated standard gRPC health checks |
| `/healthz`, `/metrics` | None | Health probes and Prometheus metrics |

## Quick Start

### Server (Kubernetes)

See [deploy/k8s/README.md](deploy/k8s/README.md) for prerequisites, Secret setup, Gateway API routing, and worker pods:

```sh
kubectl apply -k deploy/k8s/krakozhia
```

Single-reviewer worker container images live in `deploy/docker/Dockerfile.worker-agy` and `deploy/docker/Dockerfile.worker-codex` with `go-modern-guidelines` `v0.1.1` pre-built.

### CLI

Install the CLI binary into your default `GOBIN`:

```sh
go install .
```

Create `~/.config/krakozhia/config.json` with mode `0600` (or set `KRAKOZHIA_API_TOKEN` in your environment):

```json
{
  "url": "https://reviews.example.com",
  "grpc_url": "grpcs://grpc.example.com:9090",
  "token": "<bearer-token>",
  "source_agent": "antigravity"
}
```

`grpc_url` (or `KRAKOZHIA_GRPC_URL`) is optional and defaults to `url` when omitted. Unknown legacy keys in existing config files are ignored.

### Desktop App (macOS)

The native macOS GPUI client in `desktop/` connects to gRPC `:9090` with Keychain auth and streams `WorkspaceService.WatchWorkspace` into `WorkspaceStore`. It provides a `Dashboard` (open reviews KPI, attention queue, agent pulse, and review/audit activity), the `Reviews` inbox and workbench (compacted file tree, unified or split diffs, inline comments, multi-agent audits, findings queue, live Review Graph tab, inline `design_doc_md` rendering, native Mermaid and DAG diagrams, `WatchReviewEvents` updates, and macOS notifications), a searchable `Prompts` catalog, and `Settings`. `Cmd+K` opens a local quick-jump palette over active reviews, pages, and commands. The app handles `krakozhia://home`, `krakozhia://reviews`, `krakozhia://reviews/<id>`, `krakozhia://prompts`, and `krakozhia://settings` deep links. Install Xcode `MetalToolchain` before you build (`xcodebuild -downloadComponent MetalToolchain`).

```sh
cargo run --manifest-path desktop/Cargo.toml
cargo test --manifest-path desktop/Cargo.toml
```

## CLI Reference

| Command | Purpose |
| :--- | :--- |
| `krakozhia help [command...] [--all]` | Show grouped CLI help, command details, or the full command and flag reference without requiring config |
| `krakozhia serve` | Run the gRPC server (`:9090`, optional internal plaintext `:9091`), HTTP MCP/health/metrics server (`:8080`), and optional in-process review workflow worker |
| `krakozhia review <push\|list\|watch\|audit\|worker\|delete> [options]` | Push pre-push snapshots (optional `--design-doc <file.md>`), list reviews, wait for live gRPC events, trigger audits, run the Temporal reviewer worker, or delete a review |
| `krakozhia skills <sync\|list\|show\|delete> [options]` | Validate and sync multi-file review skills to PostgreSQL with optional overlays and scope metadata, or list, inspect, and delete stored skills |

<details>
<summary><strong>Server environment variables (<code>krakozhia serve</code>)</strong></summary>

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `KRAKOZHIA_DB_DSN` | required | PostgreSQL connection string |
| `KRAKOZHIA_API_TOKEN` | required | Bearer token for `/mcp` and `krakozhia.v1.*` gRPC services |
| `KRAKOZHIA_LISTEN` | `:8080` | HTTP listen address |
| `KRAKOZHIA_GRPC_LISTEN` | `:9090` | gRPC listen address |
| `KRAKOZHIA_GRPC_INTERNAL_LISTEN` | empty | Optional plaintext ClusterIP-only gRPC listen address (for example `:9091`, Bearer auth) |
| `KRAKOZHIA_GRPC_TLS_CERT` | empty | Optional PEM TLS certificate file for `:9090` gRPC (hot-reloaded on renewal; requires `KRAKOZHIA_GRPC_TLS_KEY`) |
| `KRAKOZHIA_GRPC_TLS_KEY` | empty | Optional PEM TLS private key file for `:9090` gRPC (hot-reloaded on renewal; requires `KRAKOZHIA_GRPC_TLS_CERT`) |
| `KRAKOZHIA_PUBLIC_URL` | `krakozhia://` | Canonical base URL for review links (accepts `krakozhia://`, `http`, or `https` URLs) |
| `KRAKOZHIA_TEMPORAL_ADDRESS` | empty | Optional Temporal frontend `host:port` for durable multi-agent code review workflows |
| `KRAKOZHIA_TEMPORAL_NAMESPACE` | `default` | Temporal namespace for review audit workflows |
| `KRAKOZHIA_TEMPORAL_TASK_QUEUE` | `krakozhia-review-workflow` | Temporal workflow task queue name |
| `KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER` | `false` | Run the pure-Go `krakozhia-review-workflow` worker in-process (`true` or `false`; requires `KRAKOZHIA_TEMPORAL_ADDRESS`) |
| `KRAKOZHIA_TEMPORAL_UI_URL` | empty | Optional Temporal Web UI base URL for workflow deep links in the desktop review workbench |

</details>

## MCP Client Setup

<details open>
<summary><strong>Claude Code</strong></summary>

```sh
claude mcp add --transport http --scope user krakozhia https://reviews.example.com/mcp \
  --header "Authorization: Bearer ${KRAKOZHIA_API_TOKEN}"
```

</details>

<details>
<summary><strong>Antigravity / Gemini (<code>mcp_config.json</code>)</strong></summary>

```json
{
  "mcpServers": {
    "krakozhia": {
      "serverUrl": "https://reviews.example.com/mcp",
      "headers": {
        "Authorization": "Bearer ${KRAKOZHIA_API_TOKEN}"
      }
    }
  }
}
```

</details>

<details>
<summary><strong>Codex (<code>~/.codex/config.toml</code>)</strong></summary>

```toml
[mcp_servers.krakozhia]
url = "https://reviews.example.com/mcp"
bearer_token_env_var = "KRAKOZHIA_API_TOKEN"
```

</details>

<details>
<summary><strong>OpenCode (<code>opencode.json</code>)</strong></summary>

```json
{
  "mcp": {
    "krakozhia": {
      "type": "remote",
      "url": "https://reviews.example.com/mcp",
      "headers": {
        "Authorization": "Bearer {env:KRAKOZHIA_API_TOKEN}"
      }
    }
  }
}
```

</details>
