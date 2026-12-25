# krakozhia

[![CI](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml/badge.svg)](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml)
![Rust 2024](https://img.shields.io/badge/Rust-2024-000000?logo=rust&logoColor=white)

Self-hosted pre-push code review server and hybrid knowledge base with one bounded multi-agent Temporal workflow, typed deterministic activities, RustFS artifact storage, database-backed review skills, a Rust `ratatui` terminal client (`ktui`) for Rex, and plain Markdown rules and skills under `kb/`. Runs as a 10-crate Rust workspace (`edition = "2024"`) deployed to the `wodka` Kubernetes cluster with Zot images, PostgreSQL 19 (`pgvector` and `pg_trgm`), RustFS (S3-compatible), and one HTTP/JSON + SSE listener on port `8080`.

## Architecture

![Krakozhia system architecture](docs/diagrams/architecture.svg)

| Crate | Package / Binary | Purpose |
| :--- | :--- | :--- |
| `crates/protocol` | `krakozhia-protocol` (lib) | Shared `serde` DTOs, `ReviewStep` and `SpecialistLens` enums, event envelopes, error types, URL and repo-name normalization, review ID validation, typed Temporal contracts, and secret scanner |
| `crates/artifacts` | `krakozhia-artifacts` (lib) | RustFS S3-compatible artifact store, typed object keys, safe path helpers, and `tar.zst` archive codecs |
| `crates/review-graph` | `krakozhia-review-graph` (lib) | Stage 0 diff gate, bundle builder, disk anchor verifier, plan validation, deterministic fallback planning, prompt builders, and strict reviewer JSON schemas |
| `crates/client` | `krakozhia-client` (lib) | Shared async HTTP/JSON and reconnecting SSE client for `krakozhia` CLI and `ktui` |
| `crates/impact` | `krakozhia-impact` (lib) | Deterministic tree-sitter `IMPACT.md` caller and test analyzer with typed `ImpactError` |
| `crates/store` | `krakozhia-store` (lib) | PostgreSQL 19 (`sqlx`, `pgvector`, `pg_trgm`) store with pure JSONB `ReviewState`, migrations, and ephemeral test database helper |
| `crates/server` | `krakozhia-server` | `axum` HTTP/JSON + SSE server on `:8080`, bounded `LiveProgressMap`, stateless `rmcp` `/mcp` server (13 tools), Gemini Embedding 2 client, Prometheus metrics, and in-process `temporalio-sdk` workflow worker hosting `ReviewWorkflow` and `save_audit_result` |
| `crates/worker` | `krakozhia-worker` | Standalone `temporalio-sdk` activity worker serving typed deterministic `codex` and `agy` activities on `krakozhia-review-codex` and `krakozhia-review-agy` |
| `crates/cli` | `krakozhia` | CLI for pushing review snapshots with deterministic `IMPACT.md` analysis, watching SSE events, triggering audits, checking health, syncing review skills, and managing the knowledge base |
| `crates/ktui` | `ktui` | `ratatui` terminal workbench for Rex over HTTP/JSON and SSE |

## Interactive Code Reviews

`krakozhia` hosts interactive pre-push code reviews over plain HTTP/JSON and SSE with zero auth tokens on a private LAN endpoint (`https://kb.lab.rustatian.me`). Each audit runs one bounded Temporal workflow (`ReviewWorkflow`) with typed deterministic activities: `Codex + Planner -> Specialists (or General) -> Synthesizer -> Save Result -> Main Agent Triage -> Human Fix Queue -> Approve`.

1. Run `krakozhia review push` on a feature branch to upload Git diffs, full before/after file snapshots, and a deterministic tree-sitter `IMPACT.md` graph as an immutable RustFS `revisions/{id}/{rev}/snapshot.tar.zst` archive with compact metadata and parsed hunks stored in PostgreSQL `reviews.state` JSONB (responses accept gzip compression, and the server decompresses gzip requests). Pass `--json` to read `affected_tests` in the JSON response, or run `krakozhia review impact [--json]` offline to inspect untouched callers and tests before pushing. Pass `--design-doc <file.md>` to store a secret-scanned inline design document inside `reviews.state`.
2. Call MCP `save_review_notes` to attach `summary_md` for `Base -> HEAD`, `step_summary_md` for `Rev N -> Rev N+1` on revision 2 and later, test results, optional inline `design_doc_md`, and an optional structured `diagram`. Promoting Revision 1 marks the revision ready, returns its `https://kb.lab.rustatian.me/reviews/<id>` link, and starts a bounded Temporal `ReviewWorkflow` when `KRAKOZHIA_TEMPORAL_ADDRESS` is set. Promoting Revision 2 or later starts a delta audit against the latest audited prior revision when one exists. Pass `skip_audit: true` to opt out.
3. Run `krakozhia review watch --timeout 0 <id>` to receive AI triage wakeups, approved fix lists, and status changes over the SSE event stream.
4. Read findings with MCP `get_review_findings`, verify each claim against the real code, and submit a deduplicated triage shortlist via `triage_review_findings`. After you apply approved fixes, push revision N+1, call `save_review_notes` with `step_summary_md`, and call `mark_findings_fixed`.

Use `lazygit` or local git tools to view line-by-line diffs outside `ktui`.

The database uses 6 PostgreSQL 19 tables: 2 review and skill tables (`reviews`, `review_skills`) and 4 knowledge base tables (`kb_projects`, `kb_documents`, `kb_chunks`, `kb_benchmarks`). `reviews` stores each review, its revisions, file metadata, parsed hunks, audits, runs, findings, and prompt key references inside one `state JSONB` column (`046_jsonb_reviews.sql`). Immutable revision snapshots (`revisions/{id}/{rev}/snapshot.tar.zst`), raw skill bundles (`skills/{name}/{sha256}.tar.zst`), audit manifests (`audits/{audit_id}/manifest.json`), prompt archives, step output JSON, and synthesis JSON live in RustFS S3. Mutable review notes and `design_doc_md` materialize into the worker job directory from `AuditManifest`. The migrator uses `schema_migrations` with a session-level `pg_advisory_lock`.

When `KRAKOZHIA_TEMPORAL_ADDRESS` is set on `krakozhia-server`, the server runs the `krakozhia-review-workflow` worker in-process. `ReviewWorkflow` (`review-audit-{audit_id}`) executes full audits and single-step retries (`only_step`) and exposes live state through Temporal `#[query] get_progress`. All server-side persistence executes through one idempotent `save_audit_result` activity guarded by `IS DISTINCT FROM` predicates.

- **Stage 0 (Gate at audit start)**: When starting an audit, `krakozhia-server` unpacks the revision snapshot, runs `build_review_file_bundles` and `evaluate_gate_with_bundles`, selects matching database-backed skills, and uploads `audits/{audit_id}/manifest.json` to RustFS.
- **Stage 1 (Codex, Planner, and Specialists)**: `codex_review` runs on `krakozhia-review-codex` in parallel with `agy` on `krakozhia-review-agy`. Tiny diffs run `review_general` directly. Larger diffs run `plan_review` to pick 1 to 4 typed specialist activities (`review_correctness_security`, `review_standards_simplification`, `review_tests_verification`, `review_performance_systems`, `review_infra_ops`), falling back deterministically if planning fails.
- **Stage 2 (Anchor Verification and Synthesis)**: Each finding-producing activity verifies finding anchors deterministically on disk against the materialized snapshot before uploading `StepFindingsOutput`. When findings exist and `agy` is enabled, `synthesize_findings` clusters duplicates (`duplicate_of_id`, `found_by_nodes`) and auto-dismisses unrecoverable or previously dismissed findings while preserving valid untouched-file regressions.
- **Isolated Kubernetes workers**: `krakozhia-worker` runs pinned `agy` and `codex` CLIs inside `debian:trixie-slim` containers as UID/GID `65532:65532` with `tini` as PID 1. Workers create isolated home directories under `--work-root`, symlink only required auth files, pass an allowlisted environment to child CLIs (stripping `KRAKOZHIA_S3_*` and `AWS_*`), sync back rotated auth files atomically, read immutable snapshots and skill bundles from RustFS S3, write prompt and output artifacts back to RustFS, and post transient run progress to `POST /api/v1/reviews/{id}/audits/{audit_id}/steps/{step}/progress`. The server overlays transient progress in memory through a bounded `LiveProgressMap` with tombstones and cached detail snapshots. Workers receive no database DSN, API token, or GitHub token.
- **Graceful shutdown**: On `SIGTERM`, `krakozhia-server` and `krakozhia-worker` stop accepting new work and drain cleanly.

## Hybrid Knowledge Base

`krakozhia` stores project metadata, parent and child project hierarchies, prose documents and notes, and benchmark records in PostgreSQL 19 (`044_kb_schema.sql`). `AGENTS.md`, rules, learnings, and skills remain plain Git-tracked Markdown under `kb/`.

- **Chunking and embeddings**: Documents split on heading boundaries (about 1,500 chars with 200-char overlap within one heading section, keeping fenced code blocks intact). When `GEMINI_API_KEY` is set on `krakozhia-server`, each chunk embeds individually with `gemini-embedding-2` (`outputDimensionality: 1536`, max 8 concurrent requests, 10 s timeout). Unchanged `(project_slug, source_ref, content_sha256, title)` documents with `embedding_model = "gemini-embedding-2"` skip re-embedding.
- **Hybrid retrieval and fallback**: `search_kb` runs one SQL query inside a transaction combining `pgvector` HNSW cosine search (`SET LOCAL hnsw.iterative_scan = relaxed_order`), PostgreSQL `tsvector` FTS (`websearch_to_tsquery`), and `pg_trgm` word-similarity fallback (`c.content %> $q` with `SET LOCAL pg_trgm.word_similarity_threshold = 0.3` when FTS returns fewer than 10 hits). Results fuse with Reciprocal Rank Fusion (`1 / (60 + rank)`) and deduplicate per document. When `GEMINI_API_KEY` is unset or an embedding call fails, writes and searches fall back automatically to FTS and `pg_trgm` and return a warning.
- **Benchmark tracking**: Record structured JSON metrics with commit, branch, environment, and parameters. Query and compare results against a `baseline_id` or `baseline_commit_sha` to compute numeric deltas and percent changes.

## Database-Backed Review Skills

Review skill metadata lives in PostgreSQL (`review_skills`) and compressed `tar.zst` bundles live in RustFS S3 so workers receive the exact skill set for each audit. Use `krakozhia skills sync` to validate `SKILL.md` YAML frontmatter, upload skill directories with optional per-skill `overlay_md`, and scope skills by project, language, path pattern, and lens. `PUT /api/v1/skills/{name}` validates metadata before packing in a single pass and retries optimistic overlay checks cleanly on concurrent updates. Workers cache synced skills on disk by SHA-256 content hash and remove stale directories safely after active leases close. If a skill bundle is missing from RustFS, workers log a warning and skip it.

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
| `https://kb.lab.rustatian.me/mcp` | None | Stateless Streamable HTTP MCP server exposing 13 tools: 5 review tools (`save_review_notes`, `get_review`, `get_review_findings`, `triage_review_findings`, `mark_findings_fixed`) and 8 knowledge base tools (`kb_list_projects`, `kb_upsert_project`, `kb_save_doc`, `kb_get_doc`, `kb_list_docs`, `kb_search`, `kb_record_benchmark`, `kb_query_benchmarks`) |
| `https://kb.lab.rustatian.me/api/v1/*` | None | REST JSON endpoints and SSE streams (`/api/v1/workspace/events`, `/api/v1/reviews/{id}/events`, `/api/v1/reviews/{id}/audits/{audit_id}/*`, `/api/v1/reviews/{id}/audits/{audit_id}/steps/{step}/{progress,retry}`, `/api/v1/reviews/{id}/audits/{audit_id}/findings/{finding_id}/decision`, `/api/v1/kb/*`) for `ktui`, `krakozhia`, and `krakozhia-worker` |
| `https://kb.lab.rustatian.me/reviews/{id}` | None | Plain-text review link that prints `Open this review in Rex: ktui <id>` |
| `https://kb.lab.rustatian.me/healthz`, `/metrics` | None | Health probe and Prometheus metrics (`krakozhia_http_requests_total`, `krakozhia_records_total` for `reviews`, `kb_documents`, and `kb_benchmarks`) |

## Build, Install, and Test (`Makefile`)

Images build for `linux/amd64` on the `wodka` remote BuildKit builder and push to Zot (`registry.lab.rustatian.me/krakozhia/{server,worker-agy,worker-codex}:sha-<short>`). Only `krakozhia` and `ktui` install on macOS.

| Target | Purpose |
| :--- | :--- |
| `make build-push` | Build and push `server`, `worker-agy`, and `worker-codex` images to Zot via `docker buildx build --builder wodka --platform linux/amd64 --push` |
| `make install` | Install `krakozhia` (`crates/cli`) and `ktui` (`crates/ktui`) with `cargo install --path` |
| `make sync-skills` | Run `sh kb/sync-review-skills.sh` to sync the 35 review skills into PostgreSQL |
| `make test` | Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `kb/hooks` Python unit tests |

To run PostgreSQL integration tests locally, start a `pgvector/pgvector:pg19` instance on a free localhost port and pass `KRAKOZHIA_TEST_DSN`:

```sh
env KRAKOZHIA_TEST_DSN=postgres://postgres:test@127.0.0.1:55432/krakozhia_test?sslmode=disable make test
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

`ktui` connects to HTTP/JSON and SSE endpoints at `https://kb.lab.rustatian.me`. The inbox groups active reviews (`Open`, `ChangesRequested`, `Draft`) above `Approved` and `Archived` reviews and holds all lifecycle controls (`a:Approve`, `A:Archive`, `x:Cancel`, `D:Del`). The detail view opens the latest ready revision with 3 tabs (`Graph`, `Findings`, and `Overview`) plus modal overlays.

Key controls and live refresh behavior:

- `1:Graph` is read-only and displays node cards in columns without connector lines or arrows; press `Enter` or double-click an eligible node to filter `2:Findings`.
- `2:Findings` provides `S:Send Confirmed` to submit all confirmed primary unfixed findings in one call (`use_queued: false`), then hides sent and completed findings by default until you press `h`.
- `Finding Detail` displays syntax-highlighted framed code cards, section dividers, line numbers, scrollbars, and a reusable render cache for smooth scrolling and spinner ticks.
- `3:Overview` displays the scrollable revision summary without a `Tests` table, supports vertical keyboard (`j`/`k`, arrows, `PgUp`/`PgDn`, `Home`/`End`, `g`/`G`) and mouse-wheel scrolling with `[N%]` progress indicators, and opens the Design Doc modal with `d`.
- Live SSE streams refresh the inbox and detail views automatically when a review or revision arrives.

`ktui` integrates directly with Rex:

- Emits `OSC 7501` status sequences bounded to 4096 bytes for `idle`, `working`, `blocked`, `done`, `error`, and `clear` states.
- Captures and removes `OSC7577_TOKEN` from the process environment at single-threaded startup before creating threads or child processes, and emits signed `OSC 7577` resume records with `mac=<sha256>` appended last.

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
| `krakozhia kb <projects\|docs\|search\|bench> [options]` | Manage knowledge base project hierarchies, save/get/list/delete docs and notes, run hybrid search, and record/list/compare benchmarks |

<details>
<summary><strong>Server environment variables (<code>krakozhia-server</code>)</strong></summary>

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `KRAKOZHIA_DB_DSN` | required | PostgreSQL connection string (direct session for `pg_advisory_lock`) |
| `KRAKOZHIA_S3_ENDPOINT` | required | RustFS S3 endpoint URL (for example `http://rustfs.krakozhia.svc.cluster.local:9000`) |
| `KRAKOZHIA_S3_BUCKET` | `krakozhia` | RustFS bucket name for snapshots, skill bundles, manifests, prompts, and outputs |
| `KRAKOZHIA_S3_REGION` | `us-east-1` | S3 signing region for RustFS requests |
| `KRAKOZHIA_S3_ACCESS_KEY` | required | RustFS S3 access key |
| `KRAKOZHIA_S3_SECRET_KEY` | required | RustFS S3 secret key |
| `KRAKOZHIA_LISTEN` | `127.0.0.1:8080` (`0.0.0.0:8080` in container) | HTTP listen address |
| `KRAKOZHIA_PUBLIC_URL` | `https://kb.lab.rustatian.me` | Canonical base URL for review links |
| `KRAKOZHIA_TEMPORAL_ADDRESS` | empty | Optional Temporal frontend `host:port` for bounded review audit workflows |
| `KRAKOZHIA_TEMPORAL_NAMESPACE` | `default` | Temporal namespace for review audit workflows |
| `KRAKOZHIA_TEMPORAL_TASK_QUEUE` | `krakozhia-review-workflow` | Temporal workflow task queue name |
| `KRAKOZHIA_TEMPORAL_UI_URL` | empty | Optional Temporal Web UI base URL for workflow deep links |
| `GEMINI_API_KEY` | empty | Optional Gemini API key for `gemini-embedding-2` knowledge base embeddings (unset uses FTS and `pg_trgm` fallback) |
| `KRAKOZHIA_GEMINI_BASE_URL` | `https://generativelanguage.googleapis.com` | Optional override for the Gemini Embedding REST endpoint |

</details>

<details>
<summary><strong>Worker flags and environment variables (<code>krakozhia-worker</code>)</strong></summary>

| Flag / Variable | Default | Purpose |
| :--- | :--- | :--- |
| `--temporal-address` / `KRAKOZHIA_TEMPORAL_ADDRESS` | required | Temporal frontend `host:port` |
| `--temporal-namespace` / `KRAKOZHIA_TEMPORAL_NAMESPACE` | `default` | Temporal namespace |
| `--url` / `KRAKOZHIA_URL` | `https://kb.lab.rustatian.me` | Krakozhia HTTP server base URL |
| `KRAKOZHIA_S3_ENDPOINT` | required | RustFS S3 endpoint URL (for example `http://rustfs.krakozhia.svc.cluster.local:9000`) |
| `KRAKOZHIA_S3_BUCKET` | `krakozhia` | RustFS bucket name for snapshots, skill bundles, manifests, prompts, and outputs |
| `KRAKOZHIA_S3_REGION` | `us-east-1` | S3 signing region for RustFS requests |
| `KRAKOZHIA_S3_ACCESS_KEY` | required | RustFS S3 access key (stripped from child CLI environments) |
| `KRAKOZHIA_S3_SECRET_KEY` | required | RustFS S3 secret key (stripped from child CLI environments) |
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
