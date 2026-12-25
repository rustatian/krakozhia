# krakozhia

[![CI](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml/badge.svg)](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml)
![Rust 2024](https://img.shields.io/badge/Rust-2024-000000?logo=rust&logoColor=white)

Self-hosted Temporal-native code review system and hybrid knowledge base. Runs as a 6-crate Rust workspace (`edition = "2024"`) deployed to the `wodka` Kubernetes cluster with Zot images, Temporal Server, RustFS S3 storage, and PostgreSQL 19 (`pgvector` and `pg_trgm`) for the 4 knowledge base tables.

## Architecture

![Krakozhia system architecture](docs/diagrams/architecture.svg)

| Crate | Package / Binary | Purpose |
| :--- | :--- | :--- |
| `crates/protocol` | `krakozhia-protocol` (lib) | Shared `serde` DTOs, `ReviewStep` and `SpecialistLens` enums, Temporal workflow and activity contracts, optional `temporal-client` gRPC client (`ReviewTemporalClient`), URL helpers, and secret scanner |
| `crates/artifacts` | `krakozhia-artifacts` (lib) | RustFS S3 client, typed keys (`reviews/{id}/rev-{n}.tar.zst`, `skills/bundle.tar.zst`), safe path helpers, and `tar.zst` archive codecs |
| `crates/server` | `krakozhia-server` | `axum` HTTP/JSON server on `:8080`, stateless `rmcp` `/mcp` server (8 KB tools), folded KB PostgreSQL 19 store (4 tables), Gemini Embedding 2 client, Prometheus metrics, and in-process `ReviewWorkflow` worker |
| `crates/worker` | `krakozhia-worker` | Standalone `temporalio-sdk` activity worker serving typed deterministic `codex` and `agy` activities on `krakozhia-review-codex` and `krakozhia-review-agy`, with worker-owned prompts, strict JSON schemas, disk anchor verification, ETag-cached `skills/bundle.tar.zst`, and inline Temporal outcomes |
| `crates/cli` | `krakozhia` | CLI for packing full-repo snapshots, uploading them to RustFS, driving `ReviewWorkflow` over Temporal gRPC (`review push`, `triage`, `watch`, `list`, `delete`), and uploading `skills/bundle.tar.zst` (`skills upload`) |
| `crates/ktui` | `ktui` | `ratatui` terminal workbench for Rex connected directly to Temporal Frontend gRPC |

## Temporal-Native Code Reviews

Temporal `ReviewWorkflow` (`review-{review_id}`) is the single source of truth and database for code reviews. Open reviews remain active until approved or archived, and closed reviews follow the Temporal namespace 7-day retention window (`168h0m0s`).

- **Queries and updates**: `ReviewWorkflow` exposes `#[query] get_state` for the full `ReviewWorkflowState` and 5 validated `#[update]` handlers: `push_revision`, `submit_triage`, `submit_fix_plan`, `update_status`, and `cancel_audit`.
- **Visibility memos**: `ReviewWorkflow` updates memo key `summary` (`ReviewSummary`) on initialization, plan completion, each step completion, and updates so `ktui` and `krakozhia review list` read all reviews in one `list_workflows` RPC.
- **Inline activity results**: All 9 worker activities return `PlanOutcome`, `StepOutcome`, and `SynthesisOutcome` directly through Temporal with zero step-output or prompt objects in RustFS and zero HTTP progress callbacks.
- **Two RustFS object patterns**: RustFS bucket `krakozhia` stores only `reviews/{review_id}/rev-{revision}.tar.zst` (containing `meta.json`, `diff.patch`, optional `DESIGN_DOC.md`, full tracked `repo/`, and pre-change `before/`) and `skills/bundle.tar.zst` (containing `manifest.json` and all 35 review skills with merged overlays).

Workflow sequence:

1. Run `krakozhia review push` on a feature branch. The CLI collects the full tracked repository (`git cat-file --batch` for commits, direct filesystem reads for `--working-tree`), `before/` contents for changed files, and `diff.patch`, scans changed files, `diff.patch`, and provided Markdown flags for secrets, evaluates the diff gate locally, uploads `reviews/{id}/rev-{n}.tar.zst` to RustFS, starts or updates `ReviewWorkflow`, and polls every 2 seconds until the audit finishes (`awaiting_triage`, `awaiting_human`, `failed`, or closed).
2. `ReviewWorkflow` runs `codex_review` on `krakozhia-review-codex` in parallel with `agy` on `krakozhia-review-agy`. Tiny diffs run `review_general`. Larger diffs run `plan_review` to pick 1 to 4 typed specialist activities (`review_correctness_security`, `review_standards_simplification`, `review_tests_verification`, `review_performance_systems`, `review_infra_ops`), verify anchors directly against `repo/` and `before/`, and run `synthesize_findings` when findings exist.
3. Inspect the returned findings against real code, then run `krakozhia review triage <id> --file triage.json` (or `--stdin`) to submit verdicts and wait for the human decision in `ktui`.
4. Approve findings in `ktui` (`S:Send Confirmed`), apply only the approved fixes, push Revision `N+1` with `krakozhia review push --review <id> --fixed <ids>`, and repeat until the human approves (`a:Approve`) or archives (`A:Archive`) the review in `ktui`.

Isolated Kubernetes workers run pinned `agy` and `codex` CLIs inside `debian:trixie-slim` containers as UID/GID `65532:65532` with `tini` as PID 1. Workers cache `skills/bundle.tar.zst` by RustFS ETag, extract each snapshot into an ephemeral job directory with `cwd = repo/`, run `rg` and `git` directly against the full repository, strip `KRAKOZHIA_S3_*` and `AWS_*` from child CLI environments, and receive no database DSN, API token, or GitHub token.

## Hybrid Knowledge Base

PostgreSQL 19 keeps only the 4 knowledge base tables (`kb_projects`, `kb_documents`, `kb_chunks`, `kb_benchmarks`). Migration `047_drop_reviews_and_skills.sql` drops legacy `reviews` and `review_skills` tables while preserving all KB rows.

- **Chunking and embeddings**: Documents split on heading boundaries (about 1,500 chars with 200-char overlap within one heading section, keeping fenced code blocks intact). When `GEMINI_API_KEY` is set on `krakozhia-server`, each chunk embeds individually with `gemini-embedding-2` (`outputDimensionality: 1536`, max 8 concurrent requests, 10 s timeout). Unchanged `(project_slug, source_ref, content_sha256, title)` documents with `embedding_model = "gemini-embedding-2"` skip re-embedding.
- **Hybrid retrieval and fallback**: `kb_search` runs one SQL query inside a transaction combining `pgvector` HNSW cosine search (`SET LOCAL hnsw.iterative_scan = relaxed_order`), PostgreSQL `tsvector` FTS (`websearch_to_tsquery`), and `pg_trgm` word-similarity fallback (`c.content %> $q` with `SET LOCAL pg_trgm.word_similarity_threshold = 0.3` when FTS returns fewer than 10 hits). Results fuse with Reciprocal Rank Fusion (`1 / (60 + rank)`) and deduplicate per document. When `GEMINI_API_KEY` is unset or an embedding call fails, writes and searches fall back automatically to FTS and `pg_trgm` and return a warning.
- **Benchmark tracking**: Record structured JSON metrics with commit, branch, environment, and parameters. Query and compare results against a `baseline_id` or `baseline_commit_sha` to compute numeric deltas and percent changes.

## Plain Markdown Rules and Skills (`kb/`)

Personal engineering rules and domain skills live as plain Git-tracked Markdown inside `kb/`:

- `kb/AGENTS.md`: compact always-on global rules (symlink to `~/.gemini/AGENTS.md`).
- `kb/rules/language-skills.md`: compact always-on rule for loading Rust, Go, and Swift skills and passing exact paths to subagents (symlink to `~/.gemini/config/rules/language-skills.md`).
- `kb/hooks/require-language-skills.py`: `PreToolUse` hook that blocks Rust, Go, and Swift edits until the required skills are loaded in the current context (symlink to `~/.gemini/config/hooks/require-language-skills.py`).
- `kb/skills/<name>/SKILL.md`: focused on-demand skills for Go, Rust/C, Python, Swift, docs/PR rules, Rapira, Redlamp, and RoadRunner (symlink into `~/.agents/skills/<name>`).
- `kb/overlays/<name>.md`: per-skill overlay notes merged into `SKILL.md` when packing `skills/bundle.tar.zst`.
- `kb/review-skills.json`: manifest describing all 35 packaged skills (8 from `kb/skills`, 21 from `$AGENTS_SKILLS`, 6 from `$AGENTS_SKILLS/xcode-skills`, plus `swift-testing-pro` overlay).
- `kb/sync-review-skills.sh`: minimal POSIX shell wrapper invoking `krakozhia skills upload --manifest kb/review-skills.json "$@"`.
- `skills/krakozhia/SKILL.md`: lean workflow skill for Temporal-native code reviews and the KB MCP server.

## LAN Endpoints

All traffic uses private LAN TLS routes. KB HTTP/MCP and Temporal gRPC require no auth tokens; RustFS S3 requests use SigV4 credentials (`KRAKOZHIA_S3_ACCESS_KEY` and `KRAKOZHIA_S3_SECRET_KEY`).

| Endpoint | Target | Purpose |
| :--- | :--- | :--- |
| `https://kb.lab.rustatian.me/mcp` | `krakozhia-server:8080` | Stateless Streamable HTTP MCP server exposing 8 KB tools (`kb_list_projects`, `kb_upsert_project`, `kb_save_doc`, `kb_get_doc`, `kb_list_docs`, `kb_search`, `kb_record_benchmark`, `kb_query_benchmarks`) |
| `https://kb.lab.rustatian.me/api/v1/kb/*` | `krakozhia-server:8080` | KB REST JSON endpoints plus `/healthz` and `/metrics` |
| `https://temporal-grpc.lab.rustatian.me` | `temporal-frontend-h2c:7233` | Temporal Frontend gRPC (`HTTPRoute` over `h2c`) used by `krakozhia` CLI and `ktui` |
| `https://s3.lab.rustatian.me` | `rustfs:9000` | RustFS S3 (`HTTPRoute`, SigV4 credentials) used by `krakozhia` CLI (`review push`, `review delete`, `skills upload`) |

## Build, Install, and Test (`Makefile`)

Images build for `linux/amd64` on the `wodka` remote BuildKit builder and push to Zot (`registry.lab.rustatian.me/krakozhia/{server,worker-agy,worker-codex}:sha-<short>`). Only `krakozhia` and `ktui` install on macOS.

| Target | Purpose |
| :--- | :--- |
| `make build-push` | Build and push `server`, `worker-agy`, and `worker-codex` images to Zot via `docker buildx build --builder wodka --platform linux/amd64 --push` |
| `make install` | Install `krakozhia` (`crates/cli`) and `ktui` (`crates/ktui`) with `cargo install --path` |
| `make sync-skills` | Run `sh kb/sync-review-skills.sh` to pack and upload `skills/bundle.tar.zst` to RustFS |
| `make test` | Run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `kb/hooks` Python unit tests |

To run PostgreSQL integration tests locally, start a `pgvector/pgvector:pg19` instance on a free localhost port and pass `KRAKOZHIA_TEST_DSN`:

```sh
env KRAKOZHIA_TEST_DSN=postgres://postgres:postgres@127.0.0.1:15439/krakozhia make test
```

## Terminal UI (`ktui` for Rex)

`ktui` connects directly to Temporal Frontend gRPC (`https://temporal-grpc.lab.rustatian.me` by default) with no HTTP server or SSE dependency. It polls `list_workflows` every 3 seconds on the inbox and `get_state` every 1.5 seconds while an audit is running (5 seconds when idle), plus immediately on `r` or after any mutation.

- `Inbox` groups active reviews (`Open`, `ChangesRequested`, `Draft`) above `Approved` and `Archived` reviews and provides `a:Approve`, `A:Archive`, `x:Cancel`, `D:Del`, `/:Filter`, and `r:Refresh`.
- `1:Graph` shows read-only node cards in columns; press `Enter` or double-click an eligible node to filter `2:Findings`.
- `2:Findings` provides `S:Send Confirmed` to call `submit_fix_plan` with all confirmed primary unfixed findings when the audit is `awaiting_human`, then hides sent and completed findings until you press `h`.
- `3:Overview` displays the scrollable revision summary and opens the Design Doc modal with `d`.
- Rex integration emits `OSC 7501` status updates and signed `OSC 7577` resume records.

```sh
cargo install --path crates/ktui
ktui --temporal-address https://temporal-grpc.lab.rustatian.me
```

## CLI Reference

| Command | Purpose |
| :--- | :--- |
| `krakozhia [--temporal-address URL] [--temporal-namespace NS] [--temporal-task-queue Q] [--s3-endpoint URL] help [command...]` | Show grouped CLI help or command details |
| `krakozhia review push [--review ID] [--project P] [--base REF] [--range A..B] [--working-tree] [--title TEXT] [--design-doc FILE] [--summary TEXT \| --summary-file FILE] [--step-summary TEXT] [--reviewers both\|agy\|codex] [--fixed IDS] [--skip-audit] [--no-wait] [--timeout DUR] [--agent A] [--json]` | Pack full-repo snapshot, scan secrets, upload to RustFS, start or update `ReviewWorkflow`, and wait for audit completion |
| `krakozhia review triage <id> [--audit-id ID] (--file PATH \| --stdin) [--no-wait] [--timeout DUR] [--json]` | Submit verified triage verdicts and wait for the human decision |
| `krakozhia review watch <id> [--timeout DUR] [--ignore-approved]` | Poll `get_state` until the next actionable phase or status change |
| `krakozhia review list [--project P] [--status S] [-k N] [--json]` | List reviews from Temporal Visibility memos |
| `krakozhia review delete <id>` | Terminate `ReviewWorkflow` and delete `reviews/<id>/` from RustFS |
| `krakozhia skills upload [--manifest kb/review-skills.json] [--dry-run] [--json]` | Validate and upload `skills/bundle.tar.zst` to RustFS |

<details>
<summary><strong>CLI environment variables (<code>krakozhia</code>)</strong></summary>

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `KRAKOZHIA_TEMPORAL_ADDRESS` | `https://temporal-grpc.lab.rustatian.me` | Temporal Frontend gRPC endpoint (`--temporal-address` overrides) |
| `KRAKOZHIA_TEMPORAL_NAMESPACE` | `default` | Temporal namespace (`--temporal-namespace` overrides) |
| `KRAKOZHIA_TEMPORAL_TASK_QUEUE` | `krakozhia-review-workflow` | Temporal workflow task queue (`--temporal-task-queue` overrides) |
| `KRAKOZHIA_S3_ENDPOINT` | `https://s3.lab.rustatian.me` | RustFS S3 endpoint (`--s3-endpoint` overrides) |
| `KRAKOZHIA_S3_BUCKET` | `krakozhia` | RustFS bucket name |
| `KRAKOZHIA_S3_REGION` | `us-east-1` | S3 signing region for RustFS requests |
| `KRAKOZHIA_S3_ACCESS_KEY` | required for S3 commands | RustFS SigV4 access key for `review push`, `review delete`, and `skills upload` |
| `KRAKOZHIA_S3_SECRET_KEY` | required for S3 commands | RustFS SigV4 secret key for `review push`, `review delete`, and `skills upload` |
| `AGENTS_SKILLS` | `~/.agents/skills` | Local skills root referenced by `$AGENTS_SKILLS` entries in `kb/review-skills.json` |

</details>

<details>
<summary><strong>Server environment variables (<code>krakozhia-server</code>)</strong></summary>

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `KRAKOZHIA_DB_DSN` | required | PostgreSQL connection string for the 4 KB tables |
| `KRAKOZHIA_LISTEN` | `127.0.0.1:8080` (`0.0.0.0:8080` in container) | HTTP listen address |
| `KRAKOZHIA_TEMPORAL_ADDRESS` | empty | Optional Temporal frontend gRPC URL for hosting `ReviewWorkflow` (enables native-root TLS for `https://`) |
| `KRAKOZHIA_TEMPORAL_NAMESPACE` | `default` | Temporal namespace for `ReviewWorkflow` |
| `KRAKOZHIA_TEMPORAL_TASK_QUEUE` | `krakozhia-review-workflow` | Temporal workflow task queue name |
| `GEMINI_API_KEY` | empty | Optional Gemini API key for `gemini-embedding-2` knowledge base embeddings (unset uses FTS and `pg_trgm` fallback) |
| `KRAKOZHIA_GEMINI_BASE_URL` | `https://generativelanguage.googleapis.com` | Optional override for the Gemini Embedding REST endpoint |

</details>

<details>
<summary><strong>Worker flags and environment variables (<code>krakozhia-worker</code>)</strong></summary>

| Flag / Variable | Default | Purpose |
| :--- | :--- | :--- |
| `--temporal-address` / `KRAKOZHIA_TEMPORAL_ADDRESS` | required | Temporal frontend gRPC URL (enables native-root TLS for `https://`) |
| `--temporal-namespace` / `KRAKOZHIA_TEMPORAL_NAMESPACE` | `default` | Temporal namespace |
| `KRAKOZHIA_S3_ENDPOINT` | required | RustFS S3 endpoint URL (for example `http://rustfs.krakozhia.svc.cluster.local:9000`) |
| `KRAKOZHIA_S3_BUCKET` | `krakozhia` | RustFS bucket name for full-repo snapshots and `skills/bundle.tar.zst` |
| `KRAKOZHIA_S3_REGION` | `us-east-1` | S3 signing region for RustFS requests |
| `KRAKOZHIA_S3_ACCESS_KEY` | required | RustFS S3 access key (stripped from child CLI environments) |
| `KRAKOZHIA_S3_SECRET_KEY` | required | RustFS S3 secret key (stripped from child CLI environments) |
| `--reviewer-queue-prefix` / `KRAKOZHIA_REVIEWER_QUEUE_PREFIX` | `krakozhia-review` | Prefix for reviewer activity queues (`<prefix>-agy`, `<prefix>-codex`) |
| `--reviewers` | `agy,codex` | Comma-separated reviewer backends (`agy`, `codex`, or `agy,codex`) |
| `--work-root` | `/work` | Root directory for isolated homes, cached skills bundle, and ephemeral full-repo jobs |
| `--agy-cmd`, `--agy-mode`, `--agy-concurrency` | `agy`, `plan`, `2` | `agy` executable path, mode flag, and activity concurrency |
| `--codex-cmd`, `--codex-concurrency` | `codex`, `1` | `codex` executable path and activity concurrency (keep `1` for `auth.json` rotation) |
| `AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX` | unset | Forwarded to `agy` when set |

</details>

## MCP Client Setup

All MCP clients connect to `https://kb.lab.rustatian.me/mcp` with no authorization header for the 8 knowledge base tools.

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
