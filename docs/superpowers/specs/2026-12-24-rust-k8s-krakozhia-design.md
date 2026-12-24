# Design Specification: Rust Workspace, Local Kubernetes, Impact Graph, and Hybrid Knowledge Base

Date: 2026-12-24
Branch: `feat/rust-k8s-workspace`
Status: Draft pending approval

## 1. Intent and Why

`krakozhia` currently mixes a Go backend/CLI (`121` files, `57,513` lines) with a Rust terminal client (`tui/`, `31` files, `16,677` lines) and runs locally through Docker Compose (`compose.yaml`), native macOS reviewer workers, and a Go/Rust `Makefile`. This setup duplicates toolchains, carries Protobuf/gRPC/TLS/auth boilerplate for a single-user LAN tool, and adds local container maintenance even though the local `wodka` Kubernetes cluster already runs PostgreSQL 19, Temporal, Zot, BuildKit, and Envoy Gateway API.

In addition, two product gaps exist today:
- Containerized workers cannot read untouched repository files, so review runs miss regressions in untouched callers and E2E tests (for example, `redlamp.me` PR #464 where adding `'Полено'` to `web/App.tsx:48` broke untouched `e2e/tutor.spec.ts:297`).
- Agents cannot query structured project metadata, parent/child project hierarchies, prose docs/notes, or benchmark records through MCP.

This design moves `krakozhia` to one 5-crate Rust workspace (`edition = "2024"`), deploys the server and both reviewer workers to `wodka`, replaces gRPC/Protobuf with plain HTTP/JSON plus SSE on port `8080`, renames `krakozhia-tui` to `ktui`, removes animated Review Graph edge pulse arrows, adds a CLI-only deterministic `IMPACT.md` analyzer, and adds a lean hybrid Knowledge Base over MCP.

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- Replace Go, `proto/`, `buf`, `tonic`, `prost`, Docker Compose, and `scripts/start-workers.sh` with one 5-crate Rust Cargo workspace: `crates/api`, `crates/server`, `crates/worker`, `crates/cli`, and `crates/ktui`.
- Serve all REST endpoints, SSE streams, MCP Streamable HTTP (`/mcp`), `/reviews/{id}`, `/healthz`, and `/metrics` on one plaintext HTTP port (`8080`) using `axum` and `rmcp`.
- Run `krakozhia-server`, `worker-agy`, and `worker-codex` in the `wodka` Kubernetes cluster, built for `linux/amd64` with BuildKit (`tcp://10.5.0.42:1234`) and pushed to Zot (`https://registry.lab.rustatian.me/krakozhia/*`).
- Run only `krakozhia` CLI and `ktui` on macOS, connecting to `https://kb.lab.rustatian.me` with zero auth tokens.
- Keep the full Review Graph (`gate`, `planner`, `codex:full`, `agy:general`, 5 specialist lenses, `synthesizer`), delta audits, snapshot uploads, and DB-backed `review_skills`.
- Use bounded Temporal workflows on `temporalio-sdk` v1.4.0 that complete immediately after finalization; model retries as a short, serialized follow-up workflow per audit.
- Rename `krakozhia-tui` to `ktui` and remove animated edge pulse arrows from the Review Graph.
- Keep `impact_md` storage, snapshot materialization, prompt metadata, and updated anchor/lens rules in PR 1, then build the CLI-only `tree-sitter` `IMPACT.md` analyzer in PR 3.
- Add a focused, lean hybrid Knowledge Base in PR 4 using PostgreSQL relational tables, `tsvector`, `pg_trgm`, `pgvector` HNSW, heading-aware Markdown chunking, and `gemini-embedding-2` (1536 dimensions, prompt-prefix retrieval formatting, API-normalized vectors) with automatic FTS/`pg_trgm` fallback.

### Non-Goals
- Public internet exposure, user accounts, API bearer tokens, or in-process TLS certificate reloading on `krakozhia`.
- Local Docker Compose or local PostgreSQL/Temporal containers.
- Native macOS reviewer workers or host checkout flags (`--repo-map`, `--repo-root`, `--skills-dir`).
- Storing `AGENTS.md`, rules, learnings, or skills as KB documents (keep plain Git-tracked Markdown files in `kb/`).
- Knowledge Base views inside `ktui` (`ktui` remains review-only).
- GitHub mirroring, tutorial generation, LLM chat distillation, project briefs, cross-encoder reranking, multi-hop graph links, or async enrichment job queues.
- Backward-compatibility branches, `GetVersion`, or workflow patching inside Temporal workflows (`AGENTS.md`).

### Anti-Goals
- Translating Go boilerplate line-for-line into Rust without removing dead layers (`OpsService.GetPrompts`, unused `claude` runner branch, 348 lines of PHP namespace unescaping, host-only worker paths, and the 7-day open Temporal loop).
- Using regex or ad-hoc token scanners for AST imports, declarations, or enclosing UI arrays in `IMPACT.md`.
- Linking `sqlx` into `crates/worker` or linking `tree-sitter` / `ignore` into Linux server or worker container images.
- Replacing `schema_migrations` with `sqlx::migrate!` (`_sqlx_migrations`) against the live `wodka` PostgreSQL database.
- Leaving Cilium Envoy's default request timeout active on SSE or `/mcp` streaming routes.
- Keeping an unguarded polling timer for `agent_presence` when an RAII `Drop` guard handles abrupt SSE disconnects directly.

## 3. Cluster Environment and Constraints (`wodka`)

All backend workloads run in the existing `wodka` cluster (Talos Linux `v1.14.8`, Kubernetes `v1.36.8`, Cilium `1.20.6` Envoy Gateway API `v1.6.3`, ArgoCD GitOps):

- **PostgreSQL 19 (CloudNativePG):** Connect directly to `app-db-rw.database.svc.cluster.local:5432/krakozhia` (do not use PgBouncer transaction pooling, because session-level `pg_advisory_lock` requires a direct session). Extensions `vector` (`pgvector`) and `pg_trgm` are already enabled in `infrastructure/k8s/applications/postgres/manifests/12-database-krakozhia.yaml`.
- **Temporal:** `temporal-frontend.temporal.svc.cluster.local:7233` (unauthenticated, logical namespace `default`). Web UI runs at `https://temporal.lab.rustatian.me`.
- **Worker Workloads and KEDA:**
  - `Deployment/krakozhia-review-agy` scales from `0` to `4` via KEDA `ScaledObject` watching Temporal activity task queue `krakozhia-review-agy`. An `initContainer` (`seed-agy-oauth`) copies the SOPS OAuth token into a shared writable `emptyDir` at `/home/worker/.gemini/antigravity-cli/antigravity-oauth-token`.
  - `StatefulSet/krakozhia-review-codex` runs `replicas: 1` with a `2Gi` Longhorn PVC mounted at `/home/worker/.codex` to preserve writable `auth.json` token rotation.
  - Because `codex` auth tokens rotate atomically, `worker-codex` must stay at concurrency `1` per pod and must sync back regular files replaced over auth symlinks.
- **Ingress (`lan-gateway`):** Private LAN/VPN VIP `10.5.0.10` / `fd00:10:0:5::10`, wildcard TLS `lab-rustatian-me-tls`, `gatewayAPI.enableAlpn: true`. Routes `https://kb.lab.rustatian.me` to `krakozhia:8080`. No public internet route exists. PR 2 must add `timeouts: { request: "0s", backendRequest: "0s" }` on streaming rules in `infrastructure/k8s/applications/gateway/manifests/10-httproute-krakozhia.yaml`.
- **Registry and Builds:** Zot registry at `https://registry.lab.rustatian.me` (`10.5.0.41` / `fd00:10:0:5::41`, trusted Let's Encrypt TLS). Remote BuildKit at `tcp://10.5.0.42:1234` builds `linux/amd64` images.
- **Secrets:** Only `KRAKOZHIA_DB_DSN` (and `GEMINI_API_KEY` for PR 4) are mounted into `krakozhia-server`. Worker pods do not receive `KRAKOZHIA_DB_DSN`, `KRAKOZHIA_API_TOKEN`, or `KRAKOZHIA_WORKER_GITHUB_TOKEN`.
- **Skill Sync Compatibility:** `kb/sync-review-skills.sh` remains the reproducible sync script for the 35 curated review skills. The Rust CLI must preserve its exact flags and `not found` deletion error text.

## 4. Approaches Considered and Delivery Sequence

### Approaches Considered
1. **Direct 5-crate Rust workspace cutover in 4 ordered PRs (Chosen).**
   - Build `crates/{api,server,worker,cli,ktui}` directly on HTTP/JSON plus SSE, add Zot/BuildKit Dockerfiles, delete Go/`proto/`/Compose, and ship cluster manifests, `IMPACT.md`, and KB in subsequent focused PRs.
   - Trade-off: PR 1 is a large cutover diff, but avoids all throwaway edits on Go, gRPC, or Compose code and keeps PR 2, PR 3, and PR 4 small and isolated.
2. **Parallel Rust workspace beside Go across 6 smaller PRs, then delete Go.**
   - Keep Go and Rust backends side-by-side while migrating package by package.
   - Trade-off: Smaller per-PR diffs, but doubles CI runtime, maintains two backends and two wire protocols temporarily, and delays cluster cleanup.
3. **Tiny immediate PR for `ktui` rename and arrow removal on gRPC, then Approach 1.**
   - Trade-off: Ships the UI cleanup immediately, but edits `tui/` twice (once against `tonic`/`prost`, once against `reqwest`/SSE).

### Ordered 4-PR Delivery Sequence
- **PR 1 (`krakozhia`):** Create the 5-crate Rust workspace (`api`, `server`, `worker`, `cli`, `ktui`), HTTP/JSON + SSE `:8080`, `rmcp` `/mcp`, `sqlx` + `schema_migrations` migrator + `043_impact_md.sql`, bounded `temporalio-sdk` v1.4.0 workflows, `ktui` rename + arrow removal + `https://` URL support, BuildKit/Zot Dockerfiles + `Makefile`, remove Go/`proto/`/`buf`/`compose.yaml`/`scripts/start-workers.sh`, and switch `.github/workflows/ci.yaml` to Rust + `kb/hooks` Python tests. Also remove unused `OpsService.GetPrompts`, `claude` runner branch, PHP namespace unescaping, and host-only worker paths.
- **PR 2 (`infrastructure`):** Update `k8s/applications/krakozhia/` and `k8s/applications/gateway/manifests/10-httproute-krakozhia.yaml` to deploy Zot images (`registry.lab.rustatian.me/krakozhia/{server,worker-agy,worker-codex}`), use single plaintext port `8080`, add `timeouts: { request: "0s", backendRequest: "0s" }` on streaming rules, point workers to `http://krakozhia.krakozhia.svc.cluster.local:8080`, and delete `KRAKOZHIA_API_TOKEN`, `KRAKOZHIA_WORKER_GITHUB_TOKEN`, ports `9090` and `9091`, `01-certificate-grpc-tls.yaml`, and `04-service-grpc-lb.yaml`. Add `GEMINI_API_KEY` to `krakozhia-config` for PR 4.
- **PR 3 (`krakozhia`):** Add CLI-only deterministic `IMPACT.md` generation in `crates/cli` (`tree-sitter`, `ignore`, `aho-corasick`), multi-line merged context excerpts, filtered and ranked UI contract literals, affected-test output (`push --json` and `review impact`), and the `redlamp.me` PR #464 regression test fixture.
- **PR 4 (`krakozhia`):** Add Lean Hybrid Knowledge Base: `044_kb_schema.sql`, heading-aware Markdown chunker, `gemini-embedding-2` HTTP client with FTS/`pg_trgm` fallback, single-SQL RRF hybrid search, 8 MCP tools on `/mcp`, and `krakozhia kb` CLI commands.

Note on PR 1 and PR 2 cutover: Because `AGENTS.md` forbids mixed-version compatibility branches, merge PR 1, build and push the 3 Zot images, merge PR 2 (with ArgoCD sync), and reinstall macOS `krakozhia` and `ktui` binaries together. Active audit workflows can be cancelled or restarted on upgrade.

## 5. Workspace Architecture and Dependency Firewall

Use one root `Cargo.toml` workspace (`edition = "2024"`, `resolver = "3"`) with 5 crates:

- **`crates/api` (`krakozhia-api` library):**
  - Owns shared `serde` DTOs, review/audit/graph enums, SSE event envelopes, error payloads, URL normalization helpers, review ID validation, and the secret scanner.
  - Forbidden dependencies: `sqlx`, `axum`, `rmcp`, `reqwest`, `temporalio-sdk`, `ratatui`, `tree-sitter`, `ignore`.
- **`crates/server` (`krakozhia-server` binary):**
  - Owns `axum` `:8080` server, `rmcp` stateless Streamable HTTP `/mcp` handler, `sqlx` (`PgPool`, runtime `query`/`query_as`, `pgvector`), `schema_migrations` migrator, `temporalio-sdk` v1.4.0 workflow worker (`krakozhia-review-workflow`) and `temporalio-client`, in-memory broadcast SSE event hub with RAII `Drop` presence guard, Prometheus metrics, Review Graph gate/anchor/synthesis logic, and (PR 4) Gemini embedding HTTP client (`reqwest`).
  - Forbidden dependencies: `tree-sitter`, `ignore`, `ratatui`, `crossterm`.
- **`crates/worker` (`krakozhia-worker` binary):**
  - Owns `temporalio-sdk` v1.4.0 activity worker for `krakozhia-review-agy` and `krakozhia-review-codex`, `reqwest` client to `crates/server`, isolated synthetic `HOME`/`CODEX_HOME` setup, allowlisted subprocess env filter, atomic auth write-back, JSONL stream parsing for `agy` and `codex`, DB skill lease cache and materialization, and snapshot materialization (including `IMPACT.md`).
  - Forbidden dependencies: `sqlx`, `axum`, `rmcp`, `tree-sitter`, `ignore`, `ratatui`, `crossterm`.
- **`crates/cli` (`krakozhia` binary):**
  - Owns `clap` CLI (`review`, `skills`, `kb`, `healthcheck`), `reqwest` + SSE client, git diff/before/after/context collector, and (PR 3) `tree-sitter` + `ignore` + `aho-corasick` `IMPACT.md` builder.
  - Forbidden dependencies: `sqlx`, `temporalio-sdk`, `axum`, `rmcp`, `ratatui`, `crossterm`.
- **`crates/ktui` (`ktui` binary):**
  - Moved from `tui/`. Owns `ratatui`, `crossterm`, `pulldown-cmark`, `reqwest`, `eventsource-stream`, and Rex `OSC 7501` / `OSC 7577` / `rex open` integration.
  - Forbidden dependencies: `tonic`, `prost`, `sqlx`, `temporalio-sdk`, `axum`, `rmcp`, `tree-sitter`, `ignore`.

Note on secret scanner placement: Placing the secret scanner in `crates/api` lets `crates/cli` scan diffs before upload and `crates/server` enforce the same scan on MCP and REST writes without duplicating regex rules (spec call).

## 6. HTTP/JSON, SSE, and MCP Contract (`:8080`)

### Server Middleware and Limits
- Listen address: `KRAKOZHIA_LISTEN` (default `0.0.0.0:8080` in container, `127.0.0.1:8080` for local runs).
- Request body limit: `DefaultBodyLimit::max(64 * 1024 * 1024)` (64 MiB) to match the previous gRPC message cap for large review snapshots.
- Compression: `tower-http` `CompressionLayer` and `DecompressionLayer` with `gzip`. Skip response compression for `text/event-stream` responses so SSE frames flush immediately without buffering (spec call).
- Error shape: JSON `{"error":{"code":"not_found"|"invalid_argument"|"conflict"|"internal","message":"..."}}` mapped to HTTP `404`, `400`, `409`, and `500`.

### Operational Endpoints
- `GET /healthz`: returns HTTP `200` or `503` with `{"status":"ok"|"unavailable","database":"ok"|<error>}`.
- `GET /metrics`: Prometheus text format (`text/plain; version=0.0.4; charset=utf-8`) exposing `krakozhia_http_requests_total{route,status}` and `krakozhia_records_total{kind="reviews"}` (plus `kind="kb_documents"` and `kind="kb_benchmarks"` in PR 4).
- `GET /reviews/{id}`: validates `id` (`1..=128` bytes, ASCII `[A-Za-z0-9_-]`, first byte not `'-'`). Invalid returns HTTP `400` `"invalid review id\n"`. Valid returns HTTP `200` (`text/plain; charset=utf-8`, `X-Content-Type-Options: nosniff`) with exact body: `Open this review in Rex: ktui <id>\n`.
- `/mcp`: stateless `rmcp` Streamable HTTP endpoint (`POST`, `GET`, `DELETE`) with zero authentication headers.

### REST and SSE Endpoints (`/api/v1`)
All routes replace the active gRPC RPCs (`OpsService.GetPrompts` is deleted):

- **Meta and Workspace:**
  - `GET /api/v1/meta`: returns server version, `temporal_ui_url`, and enabled capabilities.
  - `GET /api/v1/workspace/events`: SSE stream sending initial workspace snapshot (`reviews_limit` and `activity_limit` query params, default `50`) followed by delta events and 15-second keepalive comments.
- **Reviews:**
  - `POST /api/v1/reviews` (create review with revision 1, optional `impact_md`)
  - `GET /api/v1/reviews` (query: `project`, `status`, `limit`)
  - `GET /api/v1/reviews/{id}` (query: `include_files`, `revision`)
  - `PATCH /api/v1/reviews/{id}/status`
  - `DELETE /api/v1/reviews/{id}`
  - `POST /api/v1/reviews/{id}/revisions` (append revision, optional `impact_md`)
  - `GET /api/v1/reviews/{id}/events`: SSE stream (query: `role=viewer|agent`, `ignore_approved=bool`). For `role=agent`, register agent presence on connect and attach an RAII `Drop` guard to the stream so disconnect (clean or abrupt) always decrements presence and emits updated presence state after clearing the session. Emit pending audit wakeup events on agent attach and send 15-second SSE keepalive comments.
- **Audits:**
  - `GET /api/v1/reviews/{id}/audits`
  - `POST /api/v1/reviews/{id}/audits` (start full or delta audit)
  - `GET /api/v1/audits/{audit_id}`
  - `GET /api/v1/audits/{audit_id}/context` (returns review detail, optional base revision detail, prior audit triage, `impact_md`, and matching DB skills)
  - `POST /api/v1/audits/{audit_id}/cancel`
  - `GET /api/v1/audits/{audit_id}/prompts`
  - `POST /api/v1/audits/{audit_id}/prompts`
  - `PATCH /api/v1/audits/{audit_id}/runs/{node_key}` (heartbeat/status/stage/session/prompt metadata update)
  - `POST /api/v1/audits/{audit_id}/runs/{node_key}/complete`
  - `POST /api/v1/audits/{audit_id}/runs/{node_key}/fail`
  - `POST /api/v1/audits/{audit_id}/runs/{node_key}/retry`
  - `POST /api/v1/audits/{audit_id}/finalize`
- **Findings and Fix Plan:**
  - `PATCH /api/v1/findings/{finding_id}/decision`
  - `POST /api/v1/reviews/{id}/findings/stage`
  - `POST /api/v1/reviews/{id}/fix-plan`
- **Skills:**
  - `GET /api/v1/skills`
  - `GET /api/v1/skills/{name}`
  - `PUT /api/v1/skills/{name}`
  - `DELETE /api/v1/skills/{name}` (returns HTTP `404` with message containing `not found` when absent so `kb/sync-review-skills.sh` ignores missing obsolete skills)
- **Knowledge Base (PR 4):**
  - `GET /api/v1/kb/projects`, `POST /api/v1/kb/projects`
  - `GET /api/v1/kb/projects/{slug}`, `PATCH /api/v1/kb/projects/{slug}`, `DELETE /api/v1/kb/projects/{slug}`
  - `GET /api/v1/kb/docs`, `POST /api/v1/kb/docs`
  - `GET /api/v1/kb/docs/{id}`, `DELETE /api/v1/kb/docs/{id}`
  - `GET /api/v1/kb/search`
  - `GET /api/v1/kb/benchmarks`, `POST /api/v1/kb/benchmarks`
  - `GET /api/v1/kb/benchmarks/compare`

### Client URL Precedence (`crates/cli` and `crates/ktui`)
1. `--url` flag
2. `KRAKOZHIA_URL` environment variable
3. Config file (`KRAKOZHIA_CONFIG`, else `~/Library/Application Support/krakozhia/config.json`, else `~/.config/krakozhia/config.json`): read `url`; silently ignore legacy `token` and `grpc_url` keys.
4. Default: `https://kb.lab.rustatian.me`.

Accept both `https://` and `http://`. Reject userinfo, non-empty paths other than `/`, query strings, and fragments.

## 7. Database Migrations and Schema

### Migrator Contract
Preserve the exact migrator behavior from `internal/store/migrate.go`:
- Table:
  ```sql
  CREATE TABLE IF NOT EXISTS schema_migrations (
      version TEXT PRIMARY KEY,
      applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
  );
  ```
- Lock: Acquire one pool connection and hold `SELECT pg_advisory_lock(hashtext('krakozhia_migrate:' || current_schema()))` for the migration run, releasing with `pg_advisory_unlock` in cleanup (5-second timeout, detached from request cancel).
- Read embedded `*.sql` migration files sorted lexicographically, skip versions already in `schema_migrations`, and apply each new file plus its `INSERT INTO schema_migrations (version) VALUES ($1)` inside one transaction.

### Migrations
- Copy `001_reviews_schema.sql`, `041_drop_non_review_tables.sql`, and `042_drop_discussions_and_followups.sql` verbatim so the live `wodka` database keeps all existing reviews, audits, findings, and skills with zero data loss.
- **PR 1 (`043_impact_md.sql`):**
  ```sql
  ALTER TABLE review_revisions
      ADD COLUMN IF NOT EXISTS impact_md TEXT NOT NULL DEFAULT '';
  ```
  Wait on `affected_tests_json`: store only `impact_md` in PR 1 (no extra unused column); PR 3 can add `affected_tests_json` if server-side listing of affected tests is needed, or compute/return it directly in CLI JSON output (spec call).
- **PR 4 (`044_kb_schema.sql`):**
  - `CREATE EXTENSION IF NOT EXISTS vector;`
  - `CREATE EXTENSION IF NOT EXISTS pg_trgm;`
  - `kb_projects`: `slug TEXT PRIMARY KEY`, `name TEXT NOT NULL`, `parent_slug TEXT NULL REFERENCES kb_projects(slug) ON DELETE RESTRICT`, `description TEXT NOT NULL DEFAULT ''`, `repo_full_name TEXT NOT NULL DEFAULT ''`, `metadata_json JSONB NOT NULL DEFAULT '{}'`, `created_at`, `updated_at`. Reject self-parenting and ancestor cycles in server write validation.
  - `kb_documents`: `id UUID PRIMARY KEY`, `project_slug TEXT NOT NULL REFERENCES kb_projects(slug) ON DELETE CASCADE`, `kind TEXT NOT NULL CHECK (kind IN ('doc', 'note'))`, `title TEXT NOT NULL`, `source_ref TEXT NOT NULL DEFAULT ''`, `body_md TEXT NOT NULL`, `tags TEXT[] NOT NULL DEFAULT '{}'`, `content_sha256 TEXT NOT NULL`, `embedding_model TEXT NOT NULL DEFAULT ''`, `created_at`, `updated_at`. Unique index on `(project_slug, source_ref)` where `source_ref <> ''`.
  - `kb_chunks`: `id BIGSERIAL PRIMARY KEY`, `doc_id UUID NOT NULL REFERENCES kb_documents(id) ON DELETE CASCADE`, `chunk_index INT NOT NULL`, `heading TEXT NOT NULL DEFAULT ''`, `content TEXT NOT NULL`, `tsv tsvector GENERATED ALWAYS AS (setweight(to_tsvector('english', coalesce(heading, '')), 'A') || setweight(to_tsvector('english', content), 'B')) STORED`, `embedding vector(1536) NULL`, `UNIQUE (doc_id, chunk_index)`. Indexes: GIN on `tsv`, GIN `gin_trgm_ops` on `content`, partial HNSW `USING hnsw (embedding vector_cosine_ops) WHERE embedding IS NOT NULL`.
  - `kb_benchmarks`: `id UUID PRIMARY KEY`, `project_slug TEXT NOT NULL REFERENCES kb_projects(slug) ON DELETE CASCADE`, `suite TEXT NOT NULL`, `name TEXT NOT NULL`, `commit_sha TEXT NOT NULL DEFAULT ''`, `branch TEXT NOT NULL DEFAULT ''`, `env_label TEXT NOT NULL DEFAULT ''`, `metrics_json JSONB NOT NULL`, `params_json JSONB NOT NULL DEFAULT '{}'`, `notes_md TEXT NOT NULL DEFAULT ''`, `recorded_at TIMESTAMPTZ NOT NULL DEFAULT NOW()`. Indexes on `(project_slug, suite, name, recorded_at DESC)` and `(commit_sha)`.

### Store Simplifications in PR 1
- Drop the dead `GetReviewFilesMetaForContext` query.
- Drop the 348 lines of PHP namespace unescaping (`unescapeSingleLineCodeSnippet`, `normalizeEscapedNamespaces`). Keep strict JSON parsing, secret scanning, and Mermaid/diagram validation.
- Single source of truth for anchor verification in `crates/server` (do not duplicate between workflow service and store layers).

## 8. Bounded Temporal Review Workflows and Workers

### Task Queues and SDK
Use `temporalio-sdk` v1.4.0 (`temporalio-sdk`, `temporalio-client`, `temporalio-macros`) and keep exact task queue names so existing KEDA autoscaling works without change:
- Workflow queue (in-process on `crates/server`): `krakozhia-review-workflow` (configurable via `KRAKOZHIA_TEMPORAL_TASK_QUEUE`).
- Activity queues (`crates/worker`): `krakozhia-review-agy` and `krakozhia-review-codex` (prefix configurable via `--reviewer-queue-prefix`, default `krakozhia-review`).

### Bounded Workflows
1. **`ReviewAuditWorkflow`** (`workflow_id = "review-audit-{audit_id}"`):
   - Step 1: Execute server activity `gate` (pure Rust: classifies `docs_only` and `tiny_diff`, performs bounded Myers delta diffing against `base_revision`, builds deterministic file bundles `B1..Bn`, filters matching DB skills, persists initial `review_audit_runs` rows and `graph_edges_json`).
   - Step 2 (`tiny_diff` or codex-only fast path): Execute `codex:full` and `agy:general` in parallel (skip whichever reviewer is disabled).
   - Step 2 (standard path): Execute `codex:full` in parallel with `planner` (`gemini-4-neon-high`, effort `high`). After `planner` finishes (falling back to deterministic plan if invalid or failed), fan out 1 to 4 active specialist lenses (`correctness-security`, `standards-simplification`, `tests-verification`, `performance-systems`, `infra-ops`, all `gemini-helium-xhigh`, effort `xhigh`).
   - Step 3: Execute server activity `validate_anchors` (checks file path, line bounds, whitespace-normalized snippet within +/- 2 lines; respects untouched-file anchor rule in Section 8).
   - Step 4: If raw findings > 0 and `agy` is enabled, execute `synthesizer` (`gemini-helium-medium`, effort `medium`). On failure, preserve raw findings and record synthesizer failure.
   - Step 5: Execute server activity `finalize` and **return immediately** so the workflow closes.
   - No 7-day idle loop, no `complete_audit` signal wait, no `retry_reviewer` update loop, and no Continue-As-New handoff.

2. **`RetryAuditNodeWorkflow`** (`workflow_id = "review-audit-{audit_id}-retry"`):
   - Use Temporal `WorkflowIdConflictPolicy::Fail` (rejects a second concurrent retry on the same audit with HTTP `409 Conflict`) and `WorkflowIdReusePolicy::AllowDuplicate` (allows a new retry once the previous retry workflow closes).
   - Allowed only for failed non-`gate`, non-`planner` nodes while no audit workflow is active for that audit.
   - Steps: run the retried node activity -> `validate_anchors` -> `synthesizer` (if raw findings > 0 and `agy` enabled) -> `finalize` -> **return immediately**.

3. **Cancellation Rules:**
   - Starting a manual audit, pushing a new revision, cancelling an audit, approving/archiving a review, or deleting a review cancels any active `review-audit-{audit_id}` or `review-audit-{audit_id}-retry` workflow through `temporalio-client`.

4. **Server Activity Timeout and Retry Policy (spec call):**
   - Server activities (`gate`, `validate_anchors`, `finalize`): `start_to_close_timeout` 60s, max 3 attempts.
   - Reviewer activities (`agy`, `codex`): `heartbeat_timeout` 60s, `start_to_close_timeout` 20m, exponential backoff retry, non-retryable on auth expiry or invalid CLI input.

### Worker (`crates/worker`)
- CLI: `krakozhia-worker --temporal-address <addr> --temporal-namespace <ns> --url <url> --reviewer-queue-prefix <prefix> --reviewers <agy|codex|agy,codex> --work-root /work [--agy-cmd agy] [--agy-mode plan] [--codex-cmd codex] [--agy-concurrency 2] [--codex-concurrency 1]`.
- Env fallbacks (so Kubernetes manifests in PR 2 do not need custom `args` overrides): `KRAKOZHIA_TEMPORAL_ADDRESS`, `KRAKOZHIA_TEMPORAL_NAMESPACE`, `KRAKOZHIA_URL`, `KRAKOZHIA_REVIEWER_QUEUE_PREFIX`, and `AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX` (forwarded to `agy` when set). CLI flags override env vars (spec call).
- Reject `--codex-concurrency > 1` only as a warning or enforce default `1` (keep default `1` per `auth.json` rotation lock).
- Removed flags and code: `--workflow-worker`, `--repo-map`, `--repo-root`, `--skills-dir`, and the unused `claude` runner branch.
- Env allowlist for reviewer subprocesses: strip `KRAKOZHIA_DB_DSN`, `KRAKOZHIA_API_TOKEN`, `KRAKOZHIA_WORKER_GITHUB_TOKEN`, `ANTIGRAVITY_HOME`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, and `XDG_*`.
- Isolated homes under `<work-root>/_isolated_home/{agy,codex}`: symlink `~/.gemini/antigravity-cli/antigravity-oauth-token` (`agy`) or `~/.codex/auth.json` + `.codex/auth.json.lock` (`codex`). On completion, failure, or cancel, `sync_back_auth()` copies newer non-empty regular files back atomically (`0600`) to the host auth path and restores the symlink.
- Snapshot materialization: fetch `GET /api/v1/audits/{audit_id}/context`, serialize shared snapshot writes per review/revision, write `files/`, `before/`, `diffs/`, `review.json`, `manifest.md`, `DESIGN_DOC.md`, `BUNDLES.md`, `PRIOR_TRIAGE.md` (delta), `IMPACT.md` (when non-empty), and DB skill lease cache symlinks.
- Heartbeats and cancellation: send `ActivityContext::record_heartbeat` every 15s (passing latest session ID for fresh-attempt resume) and throttled `PATCH /api/v1/audits/{audit_id}/runs/{node_key}` status updates. Check `ctx.is_cancelled()` and kill the subprocess process group cleanly on cancellation.
- Session resume: prefer heartbeat session ID, else `prior_session_id` (mapped to `codex:full` and `agy:general`). On non-auth/non-invalid/non-rate-limit resume failure, retry once with a fresh session in the same activity attempt.
- JSONL parsing: 4 MiB line limit, 64 KiB stderr cap, classify auth expiry, invalid input, and 429 `Retry-After` (clamped 5s to 5m).
- Write strict JSON schemas (`additionalProperties: false`) for Pass 1, Planner, and Synthesizer, plus dynamic `krakozhia-<effort>.config.toml` for Codex effort profiles.

### Prompts, Anchor Rules, and Review MCP Tools
- Include `IMPACT.md` path in `AuditPromptInput` metadata whenever `impact_md` is non-empty, delivered to `planner`, all 5 specialist lenses, `codex:full`, `agy:general`, and `synthesizer`.
- Update `LensTestsVerification` to inspect untouched unit and E2E tests listed in `IMPACT.md` for broken assertions or outdated contracts.
- Update `standards-simplification` to verify `IMPACT.md` untouched callers before flagging an export, type, constant, or parameter as unused or single-use.
- Update `correctness-security`, `performance-systems`, and `infra-ops` to review untouched callers, route consumers, and SQL readers/writers listed in `IMPACT.md`.
- Update `AuditReviewRules`, `SpecialistReviewRules`, and `SynthesizerRules`: a finding about a broken untouched file anchors on the causing diff line inside `files/<path>` (keeping `anchor_verified = true`) and cites the broken untouched `file:line` in `references[]`. `Synthesizer` must not auto-dismiss valid untouched-file regression findings.
- Expose the 5 existing review MCP tools on `/mcp`:
  1. `save_review_notes`
  2. `get_review`
  3. `get_review_findings`
  4. `triage_review_findings`
  5. `mark_findings_fixed`

## 9. `ktui` Changes (PR 1)

- Move `tui/` to `crates/ktui/` and rename Cargo package and binary from `krakozhia-tui` to `ktui`.
- Replace `tonic`, `prost`, `build.rs`, and `pb::*` with `crates/api` DTOs, `reqwest`, and `eventsource-stream` (exponential backoff SSE reconnect).
- Delete unused `GetPrompts` client code and `PromptsCatalog` types.
- Remove animated edge pulse arrows: remove `edge_pulse_phase()` calls and pulse marker rendering from `crates/ktui/src/ui/graph.rs` (and dead clock state if unused). Keep active node spinners and clean static directed edges.
- Update URL parsing to accept `https://` and `http://`, defaulting to `https://kb.lab.rustatian.me`, and rename `--grpc-url` / `KRAKOZHIA_GRPC_URL` to `--url` / `KRAKOZHIA_URL`.
- Preserve all 3 tabs (`Graph`, `Findings`, `Overview`), Design Doc modal, Prompts modal, keyboard and mouse handlers, and Rex `OSC 7501` / `OSC 7577` / `rex open` integration.

## 10. CLI and Push-Time `IMPACT.md` Analyzer

### CLI Commands (PR 1)
Binary name: `krakozhia` (`crates/cli`). Preserve all existing commands and flag contracts:
- `krakozhia healthcheck [--url URL]` (checks `<url>/healthz`).
- `krakozhia review push [--review ID] [--project P] [--base REF] [--range A..B] [--working-tree] [--title T] [--design-doc PATH] [--context PATH]... [--agent NAME] [--json]`
- `krakozhia review list [--project P] [--status S] [--limit/-k N]`
- `krakozhia review watch <id> [--timeout 30m] [--ignore-approved]` (uses SSE `GET /api/v1/reviews/{id}/events?role=agent`)
- `krakozhia review audit <review-id> [--mode full|delta] [--revision N] [--base-revision N] [--reviewers LIST] [--json]`
- `krakozhia review delete <id>`
- `krakozhia skills sync [names...] --from DIR [--only NAME] [--project P] [--languages LIST] [--path-pattern LIST] [--lens LIST] [--overlay PATH] [--enabled=true|false] [--prune] [--dry-run] [--json]`
- `krakozhia skills list [--project P] [--include-general] [--languages LIST] [--lens LIST] [--include-agnostic] [--include-disabled] [--json]`
- `krakozhia skills show <name> [--json]`
- `krakozhia skills delete <name>`
- `krakozhia help [command...]`

Note: `krakozhia review worker` is replaced by the standalone `krakozhia-worker` binary in `crates/worker`. `krakozhia skills sync` keeps exact `--path-pattern`, `--lens`, `--enabled=true`, and empty-string flag behavior required by `kb/sync-review-skills.sh`.

### Push-Time Deterministic `IMPACT.md` Analyzer (PR 3)
Runs exclusively in `crates/cli` during `krakozhia review push` (and standalone `krakozhia review impact`). There is zero worker fallback: older revisions without `impact_md` simply omit `IMPACT.md`.

Dependencies (CLI-only): `tree-sitter` plus official/standard grammars (`tree-sitter-rust`, `tree-sitter-go`, `tree-sitter-typescript` for TS and TSX, `tree-sitter-javascript` for JS and JSX, `tree-sitter-python`, `tree-sitter-swift`, `tree-sitter-html` for `.html`, and `tree-sitter-sequel` for SQL `CREATE TABLE`/`ALTER TABLE`), `ignore` (for `--working-tree` walks), and `aho-corasick`. Skip binary, vendor, `node_modules`, `target`, `dist`, build output, and generated directories.

Source tree selection:
- When `--working-tree` is false (default branch commit or `--range A..B` mode), read untouched files from the exact Git tree at `head_sha` using `git ls-tree -r -z` and `git cat-file --batch` so line numbers and excerpts match `files/<path>` and ignore uncommitted edits.
- When `--working-tree` is true, walk the working tree on disk with `ignore` (respecting `.gitignore`).

Supported UI file types (spec call): PR 3 covers `.tsx`, `.jsx`, and `.html` with `tree-sitter`. `.svelte` and `.vue` are deferred out of PR 3 until a target repository requires them, keeping AST extraction free of regex fallbacks.

Secret scanning on `IMPACT.md` (spec call):
- `crates/cli` runs the shared secret scanner from `crates/api` on every rendered untouched-file excerpt window. If a window matches a secret rule, replace only that window body with `[omitted: secret pattern matched]` so unrelated PRs are not blocked and secrets never leave the workstation.
- `crates/server` also runs the secret scanner on `impact_md` as defense in depth and rejects raw secret matches with HTTP `400`.

Four deterministic extractors:
1. **Reverse imports:** Parse imports with `tree-sitter` (1 hop for untouched production callers, up to 2 hops for untouched tests).
2. **Changed symbol references:** Extract added, modified, or deleted declarations from changed AST nodes (`func`, `type`, `const`, `var`, `export`, `pub fn`, `pub struct`, `pub enum`, `trait`, `def`, `class`, `CREATE TABLE`, `ALTER TABLE`) and match word boundaries in untouched files using `aho-corasick`.
3. **Route, API, schema, CLI, and env edges:** Extract URL/API path literals, SQL table names, CLI flag names, and environment variable names from changed lines and match untouched callers and tests.
4. **UI and contract literal edges:** For changed UI files (`.tsx`, `.jsx`, `.html`), extract string literals and `aria-label` / `data-testid` / role-name attributes from modified lines and their enclosing AST array/object/JSX declaration (for example `const navigation = [...]` around `web/App.tsx:48`).
   - Noise filters: ignore `className`, `class`, `style`, import specifier paths, and short generic tokens (fewer than 3 characters or punctuation-only).
   - Ranking: score untouched test file hits (`e2e/`, `*_test.*`, `*.spec.*`, `tests/`) by sibling-literal co-occurrence (multiple literals from the same enclosing declaration appearing near each other) and inverse document frequency (rarity across test files) before applying caps.

Output format and budgets:
- Group sections by changed file with three subsections:
  - `Untouched Callers`
  - `Untouched Tests (Code)`
  - `Untouched Tests (Contract/UI)`
- Render **merged multi-line context windows** (3 lines before and 3 lines after each hit, merging overlapping windows in the same file) with line numbers so containerized workers without repo mounts can read the surrounding `expect(...)` assertion and test title.
- Sort deterministically (score descending where ranked, then lexicographical path and line).
- Cap per-file entries and enforce a hard `64 KiB` total byte budget (`IMPACT.md`). Record explicit truncation counts whenever a section or file hits a cap (spec call: default 10 callers, 10 code tests, 10 UI/contract test windows per changed file before total-budget trimming).
- Output deduplicated affected test paths in `krakozhia review push --json` (`affected_tests`) and `krakozhia review impact [--json]`.
- Required regression fixture: reproduce `redlamp.me` PR #464 (`web/App.tsx` adding `'Полено'` to `const navigation = [...]` with untouched `e2e/tutor.spec.ts:297` asserting the five-item menu) and verify `e2e/tutor.spec.ts` ranks in `Untouched Tests (Contract/UI)` with surrounding lines visible.

## 11. Lean Hybrid Knowledge Base (PR 4)

### Scope and Retrieval Pipeline
- No learnings gate, no LLM chat distillation, no cross-encoder reranker, no multi-hop graph table, and no async enrichment queue.
- Write path (synchronous):
  1. Validate project exists and run secret scanner on `title` and `body_md`.
  2. Split `body_md` with a heading-aware Markdown chunker (~1,500 chars target, 200-char overlap, keeping fenced code blocks intact, capturing nearest H1 to H4 heading).
  3. Call Gemini Developer API `POST https://generativelanguage.googleapis.com/v1beta/models/gemini-embedding-2:embedContent` per chunk with bounded concurrency (max 8 concurrent requests, 10s timeout per request; do not assume one multi-input request returns separate vectors for `gemini-embedding-2`). Format each chunk using the `gemini-embedding-2` prompt prefix (no `taskType` or `title` fields): `title: {title_or_heading} | text: {content}`, with `outputDimensionality: 1536`.
  4. Store the returned 1536-dim vector in `kb_chunks.embedding` (API-requested `gemini-embedding-2` dimensions are already unit-normalized; verify vector length is exactly `1536` before insert).
  5. If `GEMINI_API_KEY` is unset or any chunk request fails, still save the document and chunks (setting failed chunk `embedding = NULL` and recording `embedding_model = ''` when any chunk is unembedded) so FTS and `pg_trgm` work immediately. Return a warning field indicating fallback mode.
- Search path (single SQL query):
  1. If `GEMINI_API_KEY` is set, call `embedContent` with prompt prefix `task: search result | query: {query}` and `outputDimensionality: 1536`.
  2. Resolve matching `project_slug` set: exact project, plus ancestors (`WITH RECURSIVE` when `include_parents = true`), plus descendants (`WITH RECURSIVE` when `include_children = true`).
  3. Filter by optional `kind` (`doc` | `note`) and `tags` (`tags @> $tags`).
  4. Execute one SQL query combining:
     - `pgvector` cosine HNSW scan (`SET LOCAL hnsw.iterative_scan = relaxed_order` inside the query transaction), top 40 chunks.
     - PostgreSQL `tsvector` rank (`websearch_to_tsquery('english', $q)`), top 40 chunks.
     - `pg_trgm` word similarity fallback (`SET LOCAL pg_trgm.word_similarity_threshold = 0.3` and `c.content %> $q` ordered by `word_similarity($q, c.content) DESC`), top 20 chunks when FTS returns fewer than 10 hits.
  5. Merge candidate rankings with Reciprocal Rank Fusion (`1.0 / (60 + rank)`), deduplicate per `doc_id` keeping the highest-scoring chunk excerpt, and return top `limit` (default `10`, max `50`).
- Secret hygiene: read `GEMINI_API_KEY` from server environment only. Never log, echo, or include the key in errors or responses.

### MCP Tools on `/mcp` (8 Tools)
1. `kb_list_projects` (optional `parent_slug`, returns hierarchy)
2. `kb_upsert_project` (`slug`, `name`, optional `parent_slug`, `description`, `repo_full_name`, `metadata_json`)
3. `kb_save_doc` (`project_slug`, `kind`, `title`, `body_md`, optional `source_ref`, `tags`)
4. `kb_get_doc` (`id` or `project_slug` + `source_ref`)
5. `kb_list_docs` (optional `project_slug`, `include_parents`, `include_children`, `kind`, `tags`, `limit`)
6. `kb_search` (`query`, optional `project_slug`, `include_parents`, `include_children`, `kind`, `tags`, `limit`)
7. `kb_record_benchmark` (`project_slug`, `suite`, `name`, `metrics_json`, optional `commit_sha`, `branch`, `env_label`, `params_json`, `notes_md`)
8. `kb_query_benchmarks` (`project_slug`, optional `suite`, `name`, `commit_sha`, `env_label`, `baseline_id` or `baseline_commit_sha`, `limit`; returns metric deltas against baseline when requested)

### CLI Commands (PR 4)
- `krakozhia kb projects <list|upsert|delete>`
- `krakozhia kb docs <save|get|list|delete>`
- `krakozhia kb search <query> [--project P] [--include-parents] [--include-children] [--kind doc|note] [--tag T]... [--limit N] [--json]`
- `krakozhia kb bench <record|list|compare>`

## 12. Containers, BuildKit/Zot, and CI

### Dockerfiles
Restore and adapt the worker Dockerfiles from git commit `1e6290d^1` (`deploy/docker/Dockerfile.worker-agy` and `deploy/docker/Dockerfile.worker-codex`) for the Rust workspace, removing `go-modern-guidelines` and `/home/worker/.agents/skills`. Use `cargo-chef` or BuildKit target caching so image builds stay fast:
- **`Dockerfile` (`krakozhia-server`):** Rust `bookworm` build stage compiling `--bin krakozhia-server --release`, runtime stage `gcr.io/distroless/cc-debian12:nonroot`, `USER 65532:65532`, `EXPOSE 8080`, entrypoint `["/krakozhia-server"]`. (No `tree-sitter`, no `git`, no `ripgrep`.)
- **`deploy/docker/Dockerfile.worker-agy` (`krakozhia-worker`):**
  - Build stage: Rust `bookworm` compiling `--bin krakozhia-worker --release`.
  - `cli-fetch` stage: download `AGY_VERSION=1.6.1-5833254750781440` from `https://storage.googleapis.com/antigravity-public/antigravity-cli/${AGY_VERSION}/linux-x64/cli_linux_x64.tar.gz`, verify SHA-256 `773d7e6bdcd48d5d522e09ffa100b56d3247a95d570f41ad72fe4ce4dd2f963b`, extract `antigravity` to `/usr/local/bin/agy`.
  - Runtime stage: `debian:bookworm-slim` with `ca-certificates git ripgrep tini`, user `65532:65532`, pre-created `/work` and `/home/worker/.gemini`.
  - Env: `HOME=/home/worker`, `TMPDIR=/tmp`, `AGY_CLI_DISABLE_AUTO_UPDATE=true`.
  - `USER 65532:65532`, `WORKDIR /work`, `ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/krakozhia-worker"]`, `CMD ["--reviewers", "agy", "--work-root", "/work"]`.
- **`deploy/docker/Dockerfile.worker-codex` (`krakozhia-worker`):**
  - Build stage: same Rust `krakozhia-worker` build.
  - `cli-fetch` stage: download `CODEX_TAG=rust-v0.179.0` tarballs from `https://github.com/openai/codex/releases/download/${CODEX_TAG}/`:
    - `codex-x86_64-unknown-linux-musl.tar.gz` (SHA-256 `8b465d21c85547983e2b4c789f5c05075b746fcff7cd67455b65481c78c93e74`) -> `/usr/local/bin/codex`
    - `codex-code-mode-host-x86_64-unknown-linux-musl.tar.gz` (SHA-256 `38d6eed0a9bd7c7aad9d038c9a9c3bad36edf669b9523aec4723abef11b3763a`) -> `/usr/local/bin/codex-code-mode-host`
  - Runtime stage: `debian:bookworm-slim` with `ca-certificates git ripgrep tini`, user `65532:65532`, pre-created `/work` and `/home/worker/.codex`.
  - Env: `HOME=/home/worker`, `CODEX_HOME=/home/worker/.codex`, `TMPDIR=/tmp`.
  - `USER 65532:65532`, `WORKDIR /work`, `ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/krakozhia-worker"]`, `CMD ["--reviewers", "codex", "--work-root", "/work"]`.

Note: `distroless/cc-debian12:nonroot` (not `static`) is required for `krakozhia-server` because `temporalio-sdk` (`sdk-core`) links dynamically against glibc/libgcc on standard Linux targets (spec call).

### `Makefile`
Targets:
- `build-push`: runs `docker buildx build --builder wodka --platform linux/amd64 --push` for `server`, `worker-agy`, and `worker-codex` tagged with `sha-<short>` to `registry.lab.rustatian.me/krakozhia/{server,worker-agy,worker-codex}`.
- `install`: runs `cargo install --path crates/cli` and `cargo install --path crates/ktui`.
- `sync-skills`: runs `sh kb/sync-review-skills.sh`.
- `test`: runs `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `python3 -m unittest discover -s kb/hooks -p 'test_*.py' -v`.

### CI (`.github/workflows/ci.yaml`)
- Remove `lint` (Go/`golangci-lint`/`workflowcheck`), `proto` (`buf`), and `test-windows` Go jobs.
- Jobs:
  - `rust-check` (`ubuntu-latest`): `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` with `pgvector/pgvector:pg19` service (`KRAKOZHIA_TEST_DSN=postgres://postgres:test@localhost:5432/krakozhia_test?sslmode=disable`).
  - `hooks-test` (`ubuntu-latest`): `python3 -m unittest discover -s kb/hooks -p 'test_*.py' -v`.

## 13. Left to the Builder

- Internal module and file layout inside each crate.
- Exact Rust crate versions within current compatible stable releases (except `temporalio-sdk` v1.4.x, `rmcp` v3.x, `axum` v0.8.x, `ratatui` v0.30.x).
- Exact JSON field naming on new `/api/v1/kb/*` routes where not fixed by existing MCP tool contracts or `kb/sync-review-skills.sh` flags.
- Exact RRF constant (`k = 60` default), chunk size/overlap tuning, and `IMPACT.md` per-file cap constants (within the `64 KiB` total budget).
- `ktui` Gruvbox theme details and visual layout spacing.
- Exact Temporal activity retry backoff multiplier and max interval defaults.
