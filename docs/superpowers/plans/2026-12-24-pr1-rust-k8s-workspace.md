# PR 1: 5-Crate Rust Workspace Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the Go backend/CLI, `proto/`, `buf`, Docker Compose, and `scripts/start-workers.sh` with a single 5-crate Rust workspace (`crates/{api,server,worker,cli,ktui}`) using HTTP/JSON plus SSE on port `8080`, bounded `temporalio-sdk` v1.4.0 workflows, `rmcp` v3.17.0 `/mcp`, `ktui` (renamed with animated edge arrows removed), BuildKit/Zot Dockerfiles, `Makefile`, and Rust CI.

**Architecture:** One Cargo workspace (`edition = "2024"`, `resolver = "3"`) isolates dependencies across five crates: `krakozhia-api` (pure DTOs, validation, secret scanner), `krakozhia-server` (`axum`, `rmcp`, `sqlx`, `temporalio-sdk` workflow worker), `krakozhia-worker` (`temporalio-sdk` activity worker, `reqwest`, `agy`/`codex` CLI runner), `krakozhia` CLI (`clap`, `reqwest`, `git` diff collector), and `ktui` (`ratatui`, `reqwest`, `eventsource-stream`). Legacy Go files remain until Task 8 so implementers can verify exact behavior while porting.

**Tech Stack:** `rustc 1.100.1`, Cargo edition `2024`, `resolver = "3"`, `temporalio-sdk`/`temporalio-client`/`temporalio-common`/`temporalio-macros`/`temporalio-workflow` `1.4.0`, `futures 0.3`, `rmcp 3.17.0`, `schemars 1.2.3`, `axum 0.8.9`, `tower-http 0.7.1`, `sqlx 0.9.1`, `reqwest 0.13.5`, `eventsource-stream 0.2.3`, `tokio 1`, `tokio-stream 0.1.19`, `futures-util 0.3.34`, `ratatui 0.30.2`, `crossterm 0.29.0`, `pulldown-cmark 0.13.6`, `clap 4.6.10`, `serde 1`, `serde_json 1`, `chrono 0.4.46`, `uuid 1.30.0`, `regex 1.13.2`, `globset 0.4.22`, `sha2 0.11.3`, `hex 0.4.3`, `base64 0.23.1`, `thiserror 2`, `anyhow 1`, `tracing 0.1`, `tracing-subscriber 0.3`, `tempfile 3.27.0`, PostgreSQL 19.

**Spec:** `docs/superpowers/specs/2026-12-24-rust-k8s-krakozhia-design.md`

## Global Constraints

- Five-crate workspace dependency firewall:
  - `crates/api` (`krakozhia-api`): forbidden `sqlx`, `axum`, `rmcp`, `reqwest`, `temporalio-sdk`, `ratatui`, `tree-sitter`, `ignore`.
  - `crates/server` (`krakozhia-server`): forbidden `tree-sitter`, `ignore`, `ratatui`, `crossterm`.
  - `crates/worker` (`krakozhia-worker`): forbidden `sqlx`, `axum`, `rmcp`, `tree-sitter`, `ignore`, `ratatui`, `crossterm`.
  - `crates/cli` (`krakozhia`): forbidden `sqlx`, `temporalio-sdk`, `axum`, `rmcp`, `ratatui`, `crossterm`.
  - `crates/ktui` (`ktui`): forbidden `tonic`, `prost`, `sqlx`, `temporalio-sdk`, `axum`, `rmcp`, `tree-sitter`, `ignore`.
- Single plaintext HTTP port `8080` (`KRAKOZHIA_LISTEN`, default `0.0.0.0:8080` in container, `127.0.0.1:8080` locally). Zero auth tokens, zero in-process TLS, zero `:9090`/`:9091` listeners.
- Request body limit `64 * 1024 * 1024` bytes (64 MiB). `gzip` compression and decompression on `axum`, skipping response compression on `text/event-stream`.
- Error JSON payload: `{"error":{"code":"not_found"|"invalid_argument"|"conflict"|"internal","message":"..."}}` mapped to HTTP `404`, `400`, `409`, `500`.
- Client URL precedence (`crates/cli` and `crates/ktui`): `--url` -> `KRAKOZHIA_URL` -> config file (`KRAKOZHIA_CONFIG`, `~/Library/Application Support/krakozhia/config.json`, `~/.config/krakozhia/config.json`; ignore legacy `token` and `grpc_url`) -> `https://kb.lab.rustatian.me`. Accept `https://` and `http://`; reject userinfo, non-empty paths other than `/`, query strings, and fragments.
- Preserve exact `schema_migrations(version TEXT PRIMARY KEY, applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW())` migrator and session `pg_advisory_lock(hashtext('krakozhia_migrate:' || current_schema()))`. Keep `001_reviews_schema.sql`, `041_drop_non_review_tables.sql`, and `042_drop_discussions_and_followups.sql` verbatim; add `043_impact_md.sql` (`ALTER TABLE review_revisions ADD COLUMN IF NOT EXISTS impact_md TEXT NOT NULL DEFAULT '';`).
- Preserve exact Temporal task queue names for KEDA: `krakozhia-review-workflow`, `krakozhia-review-agy`, `krakozhia-review-codex`.
- Zero `GetVersion`, workflow patching, or mixed-version server/worker compatibility branches (`AGENTS.md`).
- Bounded Temporal workflows: `ReviewAuditWorkflow` (`review-audit-{audit_id}`) and `RetryAuditNodeWorkflow` (`review-audit-{audit_id}-retry` with `WorkflowIdConflictPolicy::Fail` and `WorkflowIdReusePolicy::AllowDuplicate`). No 7-day idle loop, no `complete_audit` signal wait, no `retry_reviewer` update loop, no Continue-As-New.
- Delete dead/host-only code: `OpsService.GetPrompts`, unused `claude` runner branch, 348 lines of PHP namespace unescaping, `GetReviewFilesMetaForContext`, `--workflow-worker`, `--repo-map`, `--repo-root`, `--skills-dir`, `KRAKOZHIA_API_TOKEN`, `KRAKOZHIA_WORKER_GITHUB_TOKEN`.
- Rename `krakozhia-tui` to `ktui`; `GET /reviews/{id}` returns `Open this review in Rex: ktui <id>\n` with `X-Content-Type-Options: nosniff`. Remove animated edge pulse arrows in `crates/ktui/src/ui/graph.rs`.
- `kb/sync-review-skills.sh` compatibility: `krakozhia skills sync` accepts `--from`, `--only`, `--enabled=true|false`, `--languages`, `--path-pattern`, `--lens`, `--project`, `--overlay`, `--dry-run`, and empty-string values; `DELETE /api/v1/skills/{name}` returns HTTP `404` with message containing `not found` when absent.
- Test Postgres isolation: use `KRAKOZHIA_TEST_DSN` (`postgres://krakozhia:krakozhia@127.0.0.1:5433/krakozhia_test?sslmode=disable` locally). Every DB test creates a unique schema `test_<uuid>` and drops it on teardown.
- ASD-STE100 Simplified Technical English in all docs, comments, and commit messages with zero em-dashes or en-dashes. Signed commits (`git commit -s -S`) using Conventional Commits 1.0.0 and zero AI attribution. Never create `.superpowers/` inside the repository.
- Upstream crate verification: inspect actual crate `Cargo.toml` and source under `~/.cargo/registry/src/` (after `cargo fetch`) before using `temporalio-sdk 1.4.0`, `rmcp 3.17.0`, `tower-http 0.7.1`, `sqlx 0.9.1`, or `reqwest 0.13.5` APIs.
- Scope boundary: PR 1 only. Do NOT modify `/Users/valery/projects/opensource/github/rustatian/infrastructure` (PR 2), do NOT add `tree-sitter` `IMPACT.md` extraction (PR 3), and do NOT add KB tables/endpoints/MCP tools (PR 4).

## Review Focus

1. Existing `wodka` database already has `001`, `041`, and `042` recorded in `schema_migrations`: migrator must skip them without error and apply only `043_impact_md.sql` (Task 2 test).
2. Abrupt client disconnect on `GET /api/v1/reviews/{id}/events?role=agent`: RAII `Drop` guard must decrement watcher state and emit offline `presence` event without polling timers (Task 4 test).
3. Concurrent retry requests on two failed nodes of the same audit: deterministic `review-audit-{audit_id}-retry` workflow ID with `WorkflowIdConflictPolicy::Fail` must return HTTP `409 Conflict` to the second caller (Task 3 and Task 4 tests).
4. Large snapshot upload (>2 MiB, <=64 MiB) and unbuffered SSE streaming: `axum` accepts >2 MiB gzipped JSON bodies and skips response `gzip` on `text/event-stream` responses (Task 4 tests).
5. `kb/sync-review-skills.sh` invoking `krakozhia skills delete` on an absent skill and `krakozhia skills sync` with empty `--languages ''` and `--path-pattern ''`: server returns HTTP `404` containing `not found`, and CLI accepts empty-string flag values without error (Task 4 and Task 6 tests).

---

### Task 1: Root Cargo Workspace and `crates/api`

**Files:**
- Create: `Cargo.toml` (workspace root with `[workspace.lints]` matching `rust-best-practices` chapter 2, `[workspace.dependencies]`, `members = ["crates/api", "crates/server", "crates/worker", "crates/cli"]` initially; Task 7 adds `"crates/ktui"` when `tui/` moves to `crates/ktui`)
- Create: `crates/api/Cargo.toml`
- Create: `crates/api/src/lib.rs`
- Create: `crates/api/src/error.rs`
- Create: `crates/api/src/url.rs`
- Create: `crates/api/src/secrets.rs`
- Create: `crates/api/src/types.rs`
- Create: `crates/api/src/events.rs`
- Create: `crates/api/src/skills.rs`

**Interfaces:**
- Consumes: Go DTO/error/secret/skill behavior in `internal/api/*.go`, `internal/secrets/secrets.go`, `internal/store/reviews_diff.go`, `internal/store/skill_match.go`, `internal/server/server.go`, and `tui/src/api/types.rs`.
- Produces:
  - `ApiError { code: ErrorCode, message: String }` (`ErrorCode::{NotFound, InvalidArgument, Conflict, Internal}` with `http_status(&self) -> u16` and `ErrorEnvelope { error: ApiError }`).
  - `validate_review_id(id: &str) -> Result<(), ApiError>` (`1..=128` bytes, ASCII `[A-Za-z0-9_-]`, first byte not `'-'`).
  - `resolve_server_url(flag_url: Option<&str>, env_url: Option<&str>, config_path: Option<&Path>) -> Result<String, ApiError>` and `normalize_server_url(raw: &str) -> Result<String, ApiError>` (accept `http`/`https`, reject userinfo/path-except-`/`/query/fragment, strip trailing `/`, ignore legacy `token`/`grpc_url` keys, default `https://kb.lab.rustatian.me`).
  - `scan_secrets(text: &str) -> Option<SecretMatch>` (exact 6 rules from `internal/secrets/secrets.go`: `private-key`, `aws-access-key`, `github-token`, `api-key`, `slack-token`, `bearer-token`) and `redact_error(text: &str, max_chars: usize) -> String`.
  - `is_review_lockfile(path: &str) -> bool` (exact 11 lockfile basenames from `internal/store/reviews_diff.go`).
  - `validate_skill_name(name: &str) -> Result<String, ApiError>`, `validate_skill_lens(lens: &str) -> Result<String, ApiError>`, `compute_skill_content_hash(overlay_md: &str, files: &[ReviewSkillFileDigest]) -> String` (exact `review-skill-v1\n` SHA-256 format), `skill_matches_any_path(patterns: &[String], file_paths: &[String]) -> bool` (using `globset` or segment matcher preserving `**` semantics).
  - Shared `serde` DTOs (all `Serialize, Deserialize, Clone, Debug`) in `types.rs` and `events.rs` covering: `HealthResponse`, `ServerMeta`, `StoreStats`, `Review`, `ReviewStatus`, `ReviewRevision`, `ReviewRevisionInfo`, `ReviewTestEntry`, `ReviewDiagram`, `ReviewDiagramGroup`, `ReviewDiagramNode`, `ReviewDiagramEdge`, `ReviewDiagramReference`, `DiffHunk`, `ReviewFile`, `ReviewFileMeta`, `ReviewSummary`, `ReviewAuditSummary`, `ReviewDetail`, `CreateReviewRequest`, `AddRevisionRequest`, `UpdateReviewStatusRequest`, `SaveReviewNotesRequest`, `SaveReviewNotesResponse`, `McpReviewFileStats`, `McpGetReviewResponse`, `ReviewAudit`, `ReviewAuditMode`, `ReviewAuditStatus`, `ReviewAuditGraphEdge`, `ReviewAuditRun`, `ReviewAuditRunStatus`, `ReviewAuditNodeKind`, `ReviewFinding`, `ReviewFindingSeverity`, `ReviewFindingLikelihood`, `ReviewFindingCategory`, `ReviewFindingSide`, `ReviewFindingTriageStatus`, `ReviewFindingHumanDecision`, `ReviewFindingReference`, `ReviewAuditDetailResponse`, `StartAuditRequest`, `AuditContextResponse`, `AuditPromptRecord`, `AuditRunPrompt`, `InjectedContextItem`, `UpdateAuditRunStatusRequest`, `CompleteAuditRunRequest`, `FailAuditRunRequest`, `RetryAuditNodeRequest`, `FinalizeAuditRequest`, `TriageDecisionInput`, `TriageFindingsRequest`, `SetFindingDecisionRequest`, `StageConfirmedRequest`, `SubmitFixPlanRequest`, `MarkFindingsFixedRequest`, `ReviewSkillSummary`, `ReviewSkillDetail`, `ReviewSkillFilePayload`, `UpsertReviewSkillRequest`, `ReviewInitialState`, `ReviewEvent`, `WorkspaceSnapshot`, `WorkspaceDelta`, `WorkspaceProjectSummary`, `WorkspaceActivityItem`, `AgentStatus`, `StreamRole`, `AuditPlan`, `AuditPlanSelected`, `AuditPlanSkipped`, `AuditPlanBundle`, `SynthesizerOutput`, `SynthesizerCluster`, `SynthesizerDismissal`, `RawFindingInput`.
  - No `#[cfg]` database/HTTP/Temporal dependencies. Add `schemars::JsonSchema` behind default or direct dependency on MCP input DTOs so Task 4 can reuse them directly with `rmcp`.

- [ ] **Step 1: Create root `Cargo.toml` and `crates/api/Cargo.toml` with stub modules and write failing unit tests**
  - Tests in `crates/api/src/{error,url,secrets,skills,types}.rs`:
    - `validate_review_id`: valid IDs, empty, 129 chars, leading `-`, spaces, slashes.
    - `resolve_server_url`: precedence (`--url` > `KRAKOZHIA_URL` > `config.json` > default `https://kb.lab.rustatian.me`), ignores legacy `token` and `grpc_url`, accepts `https://` and `http://`, rejects `grpcs://`, userinfo, `/api` path, `?q=1`, `#frag`, strips trailing `/`.
    - `scan_secrets`: matches each of the 6 secret rules, does not match benign text, `redact_error` redacts entire string and truncates to `max_chars` Unicode chars.
    - `is_review_lockfile`: all 11 exact basenames true, non-lockfile false.
    - `compute_skill_content_hash`: matches Go `review-skill-v1\n` SHA-256 hex digest computed on a known fixture.
    - `skill_matches_any_path`: segment `**`, single-segment `*`, normalized backslashes, rejects `..` and empty patterns.
    - JSON round-trip test for `ReviewAuditDetailResponse`, `WorkspaceDelta`, and `SaveReviewNotesRequest` (including `impact_md` field).
- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p krakozhia-api`
  - Expected: FAIL (unimplemented stubs / missing logic).
- [ ] **Step 3: Implement `crates/api` modules**
  - Use `thiserror` for `ApiError`, private named structs (no opaque tuples), `#[expect]` instead of `#[allow]` if needed. Match exact Go rule strings and enum wire names (`snake_case`).
- [ ] **Step 4: Run verification**
  - Run: `cargo fmt --check && cargo clippy -p krakozhia-api --all-targets -- -D warnings && cargo test -p krakozhia-api`
  - Expected: PASS with zero warnings.
- [ ] **Step 5: Commit**
  - Run: `git add Cargo.toml Cargo.lock crates/api && git commit -s -S -m "feat(api): add Cargo workspace and shared krakozhia-api crate"`

---

### Task 2: `crates/server` PostgreSQL Store and Migrator

**Files:**
- Modify: `Cargo.toml` (add `"crates/server"` to `members`)
- Create: `crates/server/Cargo.toml`
- Create: `crates/server/src/lib.rs`
- Create: `crates/server/src/store/mod.rs`
- Create: `crates/server/src/store/migrate.rs`
- Create: `crates/server/src/store/migrations/001_reviews_schema.sql` (verbatim copy from `internal/store/migrations/`)
- Create: `crates/server/src/store/migrations/041_drop_non_review_tables.sql` (verbatim copy)
- Create: `crates/server/src/store/migrations/042_drop_discussions_and_followups.sql` (verbatim copy)
- Create: `crates/server/src/store/migrations/043_impact_md.sql`
- Create: `crates/server/src/store/reviews.rs`
- Create: `crates/server/src/store/audits.rs`
- Create: `crates/server/src/store/triage.rs`
- Create: `crates/server/src/store/skills.rs`
- Create: `crates/server/src/store/workspace.rs`
- Create: `crates/server/src/store/anchors.rs`

**Interfaces:**
- Consumes: `krakozhia_api` types, `validate_review_id`, `scan_secrets`, `validate_skill_name`, `validate_skill_lens`, `compute_skill_content_hash`, `skill_matches_any_path`.
- Produces (`pub struct Store` wrapping `PgPool`):
  - `Store::connect(dsn: &str) -> Result<Self, StoreError>` and `Store::from_pool(pool: PgPool) -> Self`.
  - `Store::migrate(&self) -> Result<(), StoreError>` (creates `schema_migrations`, acquires `pg_advisory_lock(hashtext('krakozhia_migrate:' || current_schema()))`, applies sorted embedded `.sql` files each in its own transaction, unlocks with 5s timeout).
  - `Store::ping(&self) -> Result<(), StoreError>` and `Store::stats(&self) -> Result<StoreStats, StoreError>`.
  - Review methods: `create_review`, `add_review_revision` (persists `impact_md`), `list_reviews`, `get_review` (returns `files`, `revisions`, `latest_audit`, `impact_md`), `update_review_status`, `delete_review`, `save_review_notes` (validates diagram limits: 12 refs, 8 KiB snippet, 16 groups, 64 nodes, 128 edges; NO PHP namespace unescaping), `get_latest_audited_revision_before`.
  - Audit/graph methods: `create_audit`, `list_audits`, `get_audit_detail`, `get_audit_context`, `cancel_audit_in_db`, `upsert_audit_gate` (initial runs + edges + plan), `apply_audit_plan`, `update_audit_run_status`, `complete_audit_run` (inserts findings using `anchors::anchor_and_normalize_finding`), `fail_audit_run`, `reset_audit_run_for_retry`, `apply_audit_synthesis`, `skip_audit_synthesizer`, `finalize_audit`, `record_audit_prompt`, `get_audit_prompts`, `list_active_audits_for_review`.
  - Triage/fix-plan methods: `triage_findings` (secret scans `summary_md`/`main_agent_note`, rejects terminal audit statuses, rejects self-duplicate and duplicate chains), `set_finding_decision`, `stage_confirmed_findings`, `submit_fix_plan`, `mark_findings_fixed`.
  - Skill methods: `list_skills` (exact project/language/`path_patterns`/lens filter semantics from `internal/store/review_skills.go`), `get_skill`, `upsert_skill` (enforces 512 files, 4 MiB/file, 16 MiB total, 256 KiB overlay, SHA-256 `content_hash`), `delete_skill` (returns `StoreError::NotFound` with message containing `not found`).
  - Workspace methods: `workspace_snapshot(reviews_limit, activity_limit)`, `review_summary(review_id)`.
  - `anchors::anchor_and_normalize_finding` and `anchors::verify_finding_anchor` (single source of truth; supports untouched-file regression rule: anchors on causing diff line inside `files/<path>`, keeps `anchor_verified = true` even when `references[]` points to an untouched file).
  - Do NOT port `GetReviewFilesMetaForContext` or PHP namespace unescaping.

- [ ] **Step 1: Verify `sqlx 0.9.1` Cargo features (`runtime-tokio`, `postgres`, `json`, `chrono`, `uuid`, `tls-rustls`), copy verbatim migrations `001`/`041`/`042`, create `043_impact_md.sql`, and write failing tests**
  - Create test helper in `crates/server/src/store/mod.rs` (`#[cfg(test)]`) that reads `KRAKOZHIA_TEST_DSN`, creates schema `test_<uuid_simple>`, sets connection `search_path` via `after_connect`, runs `store.migrate()`, and drops the schema in cleanup.
  - Tests covering:
    - `migrate_skips_existing_001_041_042_and_applies_043_impact_md` (Review Focus #1: pre-create `001`, `041`, `042` tables + `schema_migrations` rows, run `migrate()`, confirm `review_revisions.impact_md` exists with default `''` and existing rows survive untouched).
    - `migrate_is_idempotent_on_second_run`.
    - `reviews_crud_persists_impact_md_and_diagram_limits`.
    - `reviews_save_notes_rejects_secret_and_oversized_diagram`.
    - `audits_full_delta_run_findings_and_anchors` (including untouched-file regression anchor on causing diff line with `references[]` pointing to untouched `e2e/tutor.spec.ts:297`).
    - `triage_rejects_duplicate_chain_self_duplicate_and_closed_audit`.
    - `fix_plan_stage_submit_and_mark_fixed_closes_audit`.
    - `skills_upsert_list_filter_and_delete_not_found` (exact `path_patterns`, `lenses`, `project`, `enabled`, `content_hash`, and `not found` message).
    - `workspace_snapshot_excludes_archived_and_sorts_recent`.
- [ ] **Step 2: Run tests to verify failure**
  - Run: `KRAKOZHIA_TEST_DSN=postgres://krakozhia:krakozhia@127.0.0.1:5433/krakozhia_test?sslmode=disable cargo test -p krakozhia-server store`
  - Expected: FAIL (unimplemented).
- [ ] **Step 3: Implement `crates/server/src/store/*`**
  - Use runtime `sqlx::query` / `sqlx::query_as` (no compile-time `DATABASE_URL` requirement for Docker builds).
  - Use parameterized SQL exclusively (zero string interpolation of values; `test_` schema names validated ASCII `[a-z0-9_]`).
- [ ] **Step 4: Run verification**
  - Run: `cargo fmt --check && cargo clippy -p krakozhia-server --all-targets -- -D warnings && KRAKOZHIA_TEST_DSN=postgres://krakozhia:krakozhia@127.0.0.1:5433/krakozhia_test?sslmode=disable cargo test -p krakozhia-server`
  - Expected: PASS with zero warnings.
- [ ] **Step 5: Commit**
  - Run: `git add Cargo.toml Cargo.lock crates/server && git commit -s -S -m "feat(server): add Postgres store and schema_migrations runner"`

---

### Task 3: `crates/server` Review Graph and Bounded Temporal Workflows

**Files:**
- Modify: `crates/server/Cargo.toml` (add `temporalio-sdk`, `temporalio-client`, `temporalio-common`, `temporalio-macros`, `temporalio-workflow` `1.4.0`, `futures 0.3`)
- Create: `crates/server/src/reviewwf/mod.rs`
- Create: `crates/server/src/reviewwf/bundles.rs`
- Create: `crates/server/src/reviewwf/graph.rs`
- Create: `crates/server/src/reviewwf/prompts.rs`
- Create: `crates/server/src/reviewwf/activities.rs`
- Create: `crates/server/src/reviewwf/workflows.rs`
- Create: `crates/server/src/reviewwf/client.rs`
- Create: `crates/server/src/reviewwf/service.rs` (high-level `ReviewGraphService`: `plan_audit_gate`, `apply_audit_plan`, `validate_audit_anchors`, `apply_audit_synthesis`, `skip_audit_synthesizer`, `finalize_audit`)
- Modify: `crates/server/src/lib.rs`

**Interfaces:**
- Consumes: `krakozhia_api` types, `Store`, `temporalio-sdk 1.4.0` (verify exact APIs from `~/.cargo/registry/src/` first).
- Produces:
  - Constants: `WORKFLOW_QUEUE = "krakozhia-review-workflow"`, `AGY_QUEUE = "krakozhia-review-agy"`, `CODEX_QUEUE = "krakozhia-review-codex"`, `MAX_ACTIVE_SPECIALIST_LENSES = 4`, `TINY_DIFF_MAX_NON_DOC_FILES = 2`, `TINY_DIFF_MAX_CHANGED_LINES = 60`, `MAX_FILES_PER_BUNDLE = 10`.
  - Exact model/effort defaults: `planner` = `gemini-4-neon-high` / `high`, `codex:full` = `gpt-6.3-astra` / `ultra` (`krakozhia-ultra`, subagents enabled), `agy:general` & all 5 specialists = `gemini-helium-xhigh` / `xhigh`, `synthesizer` = `gemini-helium-medium` / `medium`.
  - `bundles::build_bundles(files: &[ReviewFileMeta]) -> Vec<AuditPlanBundle>` and `bundles::format_bundles_md(bundles: &[AuditPlanBundle]) -> String`.
  - `graph::classify_diff`, `graph::myers_edit_distance_capped` (cap `256`), `graph::validate_audit_plan`, `graph::build_deterministic_fallback_plan`, `graph::build_graph_edges`.
  - `prompts::{build_audit_prompt, build_specialist_audit_prompt, build_planner_prompt, build_synthesizer_prompt}`:
    - Include `IMPACT.md` path in `AuditPromptInput` metadata when `impact_md` is non-empty.
    - Updated `tests-verification` lens description and rules requiring checking impacted untouched unit and E2E tests.
    - Updated `standards-simplification` rules requiring checking `IMPACT.md` untouched callers before flagging unused exports/types/constants/parameters.
    - Updated `correctness-security`, `performance-systems`, `infra-ops` prompt instructions to inspect `IMPACT.md` consumers.
    - Updated `AuditReviewRules`, `SpecialistReviewRules`, and `SynthesizerRules`: untouched-file regression findings anchor on the causing diff line inside `files/<path>` (`anchor_verified = true`) and cite the untouched `file:line` in `references[]`; `Synthesizer` must not auto-dismiss valid untouched-file regressions.
    - Do NOT include `BasePromptTemplates()` (deleted with `OpsService.GetPrompts`).
  - Workflows (zero `GetVersion`/patching, zero 7-day idle loop, zero Continue-As-New):
    - `ReviewAuditWorkflow` (`workflow_id = "review-audit-{audit_id}"`): `gate` -> (`tiny_diff` or codex-only: parallel `codex:full` + `agy:general`; standard: parallel `codex:full` + `planner` -> fan-out 1..=4 specialists, fallback plan on invalid/failed planner) -> `validate_anchors` -> `synthesizer` (if raw findings > 0 and `agy` enabled; preserves raw findings on failure) -> `finalize` -> return immediately.
    - `RetryAuditNodeWorkflow` (`workflow_id = "review-audit-{audit_id}-retry"`): retried node activity -> `validate_anchors` -> `synthesizer` (if raw findings > 0 and `agy` enabled) -> `finalize` -> return immediately.
    - Activity timeouts: server activities (`gate`, `validate_anchors`, `finalize`) `60s`, max `3` attempts; reviewer activities (`agy`, `codex`) `heartbeat_timeout = 60s`, `start_to_close_timeout = 20m`, exponential backoff, non-retryable on `AuthExpired` / `InvalidInput`; planner/synthesizer `start_to_close_timeout = 5m`, max `2` attempts.
    - Note: Activity type names sent to `agy`/`codex` queues must be shared string constants in `krakozhia-api` (e.g., `ACTIVITY_RUN_REVIEWER`, `ACTIVITY_RUN_PLANNER`, `ACTIVITY_RUN_SYNTHESIZER`) so `crates/worker` registers the exact same names!
  - `TemporalHandle` (`client.rs`): `start_review_audit(input) -> Result<StartedWorkflow, TemporalError>`, `start_retry_node(input) -> Result<StartedWorkflow, TemporalError>` (`WorkflowIdConflictPolicy::Fail` mapped to `TemporalError::AlreadyRunning`, `WorkflowIdReusePolicy::AllowDuplicate`), `cancel_audit_workflows(audit_id)` (cancels both `review-audit-{audit_id}` and `review-audit-{audit_id}-retry` if active), `run_workflow_worker(...)`.

- [ ] **Step 1: Verify `temporalio-sdk 1.4.0` APIs from `~/.cargo/registry/src/` (macros, `ActivityOptions`, `WorkflowIdConflictPolicy`, `WorkflowIdReusePolicy`, dynamic/untyped activity dispatch by queue, `Runtime`) and add shared activity name constants to `crates/api/src/types.rs` if needed**
- [ ] **Step 2: Write failing unit tests for `bundles`, `graph`, `prompts`, and `reviewwf` service logic (plus Temporal workflow test if `temporalio-sdk` `testing` feature is straightforward, else deterministic plan/edge/state tests + live workflow check in Task 4)**
  - Tests covering:
    - `bundles_skips_context_omitted_lockfiles_and_splits_at_10`.
    - `myers_edit_distance_capped_matches_exact_and_falls_back_past_256`.
    - `validate_audit_plan_caps_at_4_overrides_models_and_skips_docs_lenses`.
    - `fallback_plan_selects_infra_perf_and_tests_deterministically`.
    - `prompts_include_impact_md_and_untouched_anchor_rules_across_all_four_builders`.
    - `workflow_ids_match_exact_contract_and_retry_conflict_policy_is_fail` (Review Focus #3).
- [ ] **Step 3: Run tests to verify failure**
  - Run: `cargo test -p krakozhia-server reviewwf`
  - Expected: FAIL.
- [ ] **Step 4: Implement `crates/server/src/reviewwf/*`**
  - Keep workflow code strictly deterministic (zero I/O, zero `SystemTime::now()`, zero random, zero non-deterministic `HashMap` iteration order: sort keys or use `BTreeMap`/`Vec`).
  - Use `krakozhia-api` constants for activity names and task queue names so `crates/worker` matches byte-for-byte.
- [ ] **Step 5: Run verification**
  - Run: `cargo fmt --check && cargo clippy -p krakozhia-api -p krakozhia-server --all-targets -- -D warnings && KRAKOZHIA_TEST_DSN=postgres://krakozhia:krakozhia@127.0.0.1:5433/krakozhia_test?sslmode=disable cargo test -p krakozhia-api -p krakozhia-server`
  - Expected: PASS with zero warnings.
- [ ] **Step 6: Commit**
  - Run: `git add crates/api crates/server Cargo.lock && git commit -s -S -m "feat(server): add Review Graph and bounded Temporal workflows"`

---

### Task 4: `crates/server` HTTP/JSON, SSE Event Hub, MCP `/mcp`, and `main.rs`

**Files:**
- Modify: `crates/server/Cargo.toml` (add `axum 0.8.9`, `tower-http 0.7.1`, `rmcp 3.17.0`, `tokio-stream 0.1.19`, `futures-util 0.3.34`, `anyhow 1`, `tracing 0.1`, `tracing-subscriber 0.3`)
- Create: `crates/server/src/events.rs` (in-memory broadcast hub, workspace & review SSE streams, RAII `Drop` agent presence guard)
- Create: `crates/server/src/metrics.rs` (Prometheus text exposition: `krakozhia_http_requests_total{route,status}`, `krakozhia_records_total{kind="reviews"}`)
- Create: `crates/server/src/http/mod.rs` (router, 64 MiB body limit, gzip skipping `text/event-stream`, error responder, `/healthz`, `/metrics`, `/reviews/{id}`, `/api/v1/*`)
- Create: `crates/server/src/http/reviews.rs`
- Create: `crates/server/src/http/audits.rs`
- Create: `crates/server/src/http/skills.rs`
- Create: `crates/server/src/mcp.rs` (stateless `rmcp 3.17.0` Streamable HTTP handler with 5 review tools: `save_review_notes`, `get_review`, `get_review_findings`, `triage_review_findings`, `mark_findings_fixed`)
- Create: `crates/server/src/main.rs`
- Modify: `crates/server/src/lib.rs`

**Interfaces:**
- Consumes: `Store`, `TemporalHandle` (behind a `trait WorkflowLauncher: Send + Sync` so HTTP/MCP integration tests use a fake launcher without requiring a live Temporal server), `ReviewGraphService`, `krakozhia_api` types/validation/secret scanner.
- Produces:
  - `build_router(state: Arc<AppState>) -> axum::Router`.
  - Complete `/api/v1/*` contract from Design Spec Section 6 (all Meta, Workspace SSE, Reviews, Review SSE, Audits, Findings/Fix Plan, Skills endpoints; `DELETE /api/v1/skills/{name}` returns `404` with `"not found"`).
  - Concurrent retry returns `409 Conflict` when `WorkflowLauncher::start_retry_node` returns `AlreadyRunning`.
  - `POST/GET/DELETE /mcp` stateless Streamable HTTP handler exposing the exact 5 review tools from `internal/reviewsvc/mcp.go` (exact descriptions, parameter names, validations, and JSON output shapes).
  - `GET /reviews/{id}` returns `Open this review in Rex: ktui <id>\n` with `X-Content-Type-Options: nosniff` (HTTP `400` `"invalid review id\n"` on invalid ID).
  - `GET /healthz` returns `{"status":"ok"|"unavailable","database":"ok"|<err>}` (HTTP `200`/`503`).
  - `GET /metrics` returns Prometheus text format.
  - `main.rs` reads `KRAKOZHIA_DB_DSN`, `KRAKOZHIA_LISTEN` (default `127.0.0.1:8080`), `KRAKOZHIA_PUBLIC_URL`, `KRAKOZHIA_TEMPORAL_ADDRESS`, `KRAKOZHIA_TEMPORAL_NAMESPACE` (default `default`), `KRAKOZHIA_TEMPORAL_TASK_QUEUE` (default `krakozhia-review-workflow`), `KRAKOZHIA_TEMPORAL_UI_URL`, runs `store.migrate()`, optionally starts in-process workflow worker when Temporal address is configured (default `true` when set), and shuts down gracefully on `SIGINT`/`SIGTERM`.

- [ ] **Step 1: Verify `rmcp 3.17.0` Streamable HTTP stateless server API and `tower-http 0.7.1` compression predicate API from `~/.cargo/registry/src/`**
- [ ] **Step 2: Write failing integration tests using `axum` TCP listener on `127.0.0.1:0` + real `krakozhia_test` schema + fake `WorkflowLauncher`**
  - Tests covering:
    - `healthz_and_metrics_and_review_hint_exact_text_and_nosniff` (including `ktui <id>\n` and `400` on `-bad`).
    - `skills_delete_missing_returns_404_with_not_found_message` (Review Focus #5).
    - `large_gzipped_review_push_over_2mib_succeeds` (Review Focus #4).
    - `sse_review_events_not_gzipped_and_agent_drop_emits_offline_presence` (Review Focus #2 & #4: connect `role=agent`, confirm `listening`, drop TCP stream abruptly, verify viewer stream receives `offline` presence event).
    - `retry_node_returns_409_conflict_when_retry_workflow_already_running` (Review Focus #3).
    - `mcp_lists_exact_5_review_tools_and_executes_save_notes_get_review_triage_mark_fixed`.
    - `workspace_events_sends_initial_snapshot_and_live_delta`.
- [ ] **Step 3: Run tests to verify failure**
  - Run: `KRAKOZHIA_TEST_DSN=postgres://krakozhia:krakozhia@127.0.0.1:5433/krakozhia_test?sslmode=disable cargo test -p krakozhia-server http mcp events`
  - Expected: FAIL.
- [ ] **Step 4: Implement `events.rs`, `metrics.rs`, `http/*`, `mcp.rs`, and `main.rs`**
  - Ensure `gzip` `CompressionLayer` uses a predicate (`compress_when`) that skips `content-type: text/event-stream` responses.
  - Ensure `AgentPresenceGuard` implements `Drop` so abrupt disconnects clean up `review_watchers` and broadcast `presence` with `agent_status: offline` synchronously (or via lock + broadcast channel send, never relying on async drop).
  - Send 15-second SSE keepalive comments (`KeepAlive::new().interval(Duration::from_secs(15)).text("keepalive")`).
- [ ] **Step 5: Run verification**
  - Run: `cargo fmt --check && cargo clippy -p krakozhia-server --all-targets -- -D warnings && KRAKOZHIA_TEST_DSN=postgres://krakozhia:krakozhia@127.0.0.1:5433/krakozhia_test?sslmode=disable cargo test -p krakozhia-server`
  - Expected: PASS with zero warnings.
- [ ] **Step 6: Commit**
  - Run: `git add crates/server Cargo.lock && git commit -s -S -m "feat(server): add HTTP/JSON API, SSE hub, and stateless rmcp server"`

---

### Task 5: `crates/worker` (`krakozhia-worker`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/worker"` to `members`)
- Create: `crates/worker/Cargo.toml` (NO `sqlx`, NO `axum`, NO `rmcp`, NO `tree-sitter`, NO `ignore`, NO `ratatui`)
- Create: `crates/worker/src/lib.rs`
- Create: `crates/worker/src/config.rs` (CLI flags + env fallbacks)
- Create: `crates/worker/src/env.rs` (allowlist filter + Unix process-group kill via `libc` / `std::os::unix::process::CommandExt`)
- Create: `crates/worker/src/isolate.rs` (synthetic homes, auth symlinks, atomic `sync_back_auth`)
- Create: `crates/worker/src/client.rs` (`reqwest` HTTP client for `/api/v1/*`)
- Create: `crates/worker/src/skills.rs` (content-addressed `/work/_skills_cache`, lease files, overlay append to `SKILL.md`, stale symlink cleanup)
- Create: `crates/worker/src/snapshot.rs` (writes `files/`, `before/`, `diffs/`, `review.json`, `manifest.md`, `DESIGN_DOC.md`, `BUNDLES.md`, `PRIOR_TRIAGE.md`, `IMPACT.md` when non-empty, `KRAKOZHIA_SKILL.md`, `base_revision/`)
- Create: `crates/worker/src/runner.rs` (`agy` and `codex` CLI args, Codex `krakozhia-<effort>.config.toml`, strict JSON schemas, 4 MiB JSONL parser, 64 KiB stderr cap, error classification, no `claude` branch)
- Create: `crates/worker/src/worker.rs` (`temporalio-sdk 1.4.0` activity worker, 15s `record_heartbeat`, throttled server status push, cancellation killing process group, fresh-session fallback)
- Create: `crates/worker/src/main.rs`

**Interfaces:**
- Consumes: `krakozhia_api` DTOs/constants/secret scanner, `crates/server` HTTP API (`/api/v1/audits/{id}/context`, `/api/v1/skills/{name}`, `/api/v1/audits/{id}/runs/{node_key}*`, `/api/v1/audits/{id}/prompts`), `temporalio-sdk 1.4.0` activity queues (`krakozhia-review-agy`, `krakozhia-review-codex`).
- Produces:
  - Binary `krakozhia-worker` accepting `--temporal-address`, `--temporal-namespace`, `--url`, `--reviewer-queue-prefix`, `--reviewers` (`agy|codex|agy,codex`), `--work-root` (default `/work`), `--agy-cmd` (default `agy`), `--agy-mode` (default `plan`), `--codex-cmd` (default `codex`), `--agy-concurrency` (default `2`), `--codex-concurrency` (default `1`).
  - Env fallbacks (CLI overrides env): `KRAKOZHIA_TEMPORAL_ADDRESS`, `KRAKOZHIA_TEMPORAL_NAMESPACE`, `KRAKOZHIA_URL`, `KRAKOZHIA_REVIEWER_QUEUE_PREFIX`, and `AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX` (forwarded to `agy` when set).
  - Exact removed flags rejected by clap: `--workflow-worker`, `--repo-map`, `--repo-root`, `--skills-dir`.
  - Exact `agy` flags: `--no-server -p <prompt> --output-format stream-json --mode <mode> --dangerously-skip-permissions [--model <m>] --add-dir <ref_dir> [--json-schema <schema>] [--add-dir <skill_dir>...] [-r <session_id>]`.
  - Exact `codex` fresh flags: `exec --ignore-user-config --ignore-rules --dangerously-bypass-approvals-and-sandbox --json --skip-git-repo-check -C <work_dir> [-m <m>] [--subagents] [-p <profile>] [--output-schema <schema>] [-o <out>] <prompt>`.
  - Exact `codex` resume flags: `exec resume --ignore-user-config --ignore-rules --dangerously-bypass-approvals-and-sandbox --json --skip-git-repo-check [-m <m>] [--output-schema <schema>] [-o <out>] <session_id> <prompt>`.

- [ ] **Step 1: Write failing unit tests for `config`, `env`, `isolate`, `skills`, `snapshot`, and `runner`**
  - Tests covering:
    - `config_env_fallbacks_and_cli_override_and_rejects_removed_flags`.
    - `env_filter_strips_db_dsn_api_token_github_token_and_passes_agy_sandbox_flag`.
    - `isolate_sync_back_auth_copies_newer_nonempty_regular_file_and_restores_symlink` (and refuses empty file, keeps newer host file, replaces `.lock` file).
    - `skills_cache_appends_overlay_to_skill_md_and_uses_lease_files`.
    - `snapshot_writes_impact_md_when_present_and_removes_stale_when_empty` (plus 2 MiB file cap, `0400` permissions, path traversal rejection).
    - `runner_builds_exact_codex_and_agy_args_and_effort_toml_no_claude`.
    - `runner_jsonl_parser_extracts_session_stage_structured_output_and_classifies_errors` (4 MiB line limit, auth expiry, invalid input, 429 `Retry-After` clamped 5s..5m, fenced JSON fallback).
- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p krakozhia-worker`
  - Expected: FAIL.
- [ ] **Step 3: Implement `crates/worker/src/*`**
  - Use `libc` directly for `kill(-pid, SIGTERM)` (no wrapper crate). Document any `unsafe` block with `// SAFETY:` (prefer safe `nix`-free `libc::kill` after checking `pid > 0`).
  - Use `std::os::unix::fs::symlink` and atomic temp-file + rename writes.
  - Validate every relative file path from snapshots and skills against path traversal (`..`, absolute paths, NUL bytes).
  - Embed `skills/krakozhia/SKILL.md` with `include_str!("../../../skills/krakozhia/SKILL.md")`.
- [ ] **Step 4: Run verification**
  - Run: `cargo fmt --check && cargo clippy -p krakozhia-worker --all-targets -- -D warnings && cargo test -p krakozhia-worker`
  - Expected: PASS with zero warnings.
- [ ] **Step 5: Commit**
  - Run: `git add Cargo.toml Cargo.lock crates/worker && git commit -s -S -m "feat(worker): add standalone Rust krakozhia-worker binary"`

---

### Task 6: `crates/cli` (`krakozhia`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/cli"` to `members`)
- Create: `crates/cli/Cargo.toml` (NO `sqlx`, NO `temporalio-sdk`, NO `axum`, NO `rmcp`, NO `ratatui`)
- Create: `crates/cli/src/lib.rs`
- Create: `crates/cli/src/main.rs`
- Create: `crates/cli/src/client.rs` (`reqwest` + `eventsource-stream` SSE client for `/api/v1/*` and `/healthz`)
- Create: `crates/cli/src/gitdiff.rs` (git diff/before/after/context collector matching `internal/gitdiff/review.go`: `--no-ext-diff --histogram --find-renames --no-color`, 256 KiB cap, lockfile/binary/submodule omission, symlink target read, secret scan before upload)
- Create: `crates/cli/src/review.rs` (`push`, `list`, `watch`, `audit`, `delete`)
- Create: `crates/cli/src/skills.rs` (`sync`, `list`, `show`, `delete` matching `kb/sync-review-skills.sh` flags exactly)

**Interfaces:**
- Consumes: `krakozhia_api` (`resolve_server_url`, `scan_secrets`, `is_review_lockfile`, `validate_skill_name`, `validate_skill_lens`, DTOs), HTTP API from Task 4.
- Produces:
  - Binary `krakozhia` with commands matching Design Spec Section 10:
    - `krakozhia healthcheck [--url URL]`
    - `krakozhia review push [--review ID] [--project P] [--base REF] [--range A..B] [--working-tree] [--title T] [--design-doc PATH] [--context PATH]... [--agent NAME] [--json]`
    - `krakozhia review list [--project P] [--status S] [--limit/-k N]`
    - `krakozhia review watch <id> [--timeout 30m] [--ignore-approved]`
    - `krakozhia review audit <review-id> [--mode full|delta] [--revision N] [--base-revision N] [--reviewers LIST] [--json]`
    - `krakozhia review delete <id>`
    - `krakozhia skills sync [names...] --from DIR [--only NAME] [--project P] [--languages LIST] [--path-pattern LIST] [--lens LIST] [--overlay PATH] [--enabled=true|false] [--prune] [--dry-run] [--json]`
    - `krakozhia skills list [--project P] [--include-general] [--languages LIST] [--lens LIST] [--include-agnostic] [--include-disabled] [--json]`
    - `krakozhia skills show <name> [--json]`
    - `krakozhia skills delete <name>`
  - No `krakozhia review worker` subcommand.
  - Note: `--languages`, `--path-pattern`, `--lens` accept `''` (empty string) and `--enabled=true` / `--enabled=false` work identically to Go Cobra/pflag for `kb/sync-review-skills.sh`.

- [ ] **Step 1: Write failing tests for `gitdiff`, `skills` flag parsing, and `client` integration against an in-process mock HTTP/SSE server**
  - Tests covering:
    - `gitdiff_collects_committed_range_and_working_tree_and_omits_lockfile_binary_too_large`.
    - `gitdiff_blocks_secret_in_changed_file_before_upload`.
    - `skills_sync_parses_exact_sync_review_skills_sh_flags_including_empty_strings` (Review Focus #5).
    - `skills_delete_prints_not_found_error_and_exits_nonzero_on_404` (Review Focus #5).
    - `review_push_and_watch_sse_and_healthcheck_roundtrip`.
- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p krakozhia`
  - Expected: FAIL.
- [ ] **Step 3: Implement `crates/cli/src/*`**
  - Use `clap` derive with explicit `value_parser` / `ArgAction::Set` so `--enabled=true`, `--languages ''`, and `--path-pattern ''` parse cleanly.
  - Support `gzip` request compression on `POST /api/v1/reviews` and `POST /api/v1/reviews/{id}/revisions` if body is large (or plain JSON; server accepts both).
  - Run `sh kb/sync-review-skills.sh --dry-run` against the built `krakozhia` binary (via `PATH` override) if feasible in manual check during Step 4.
- [ ] **Step 4: Run verification**
  - Run: `cargo fmt --check && cargo clippy -p krakozhia --all-targets -- -D warnings && cargo test -p krakozhia`
  - Expected: PASS with zero warnings.
- [ ] **Step 5: Commit**
  - Run: `git add Cargo.toml Cargo.lock crates/cli && git commit -s -S -m "feat(cli): add Rust krakozhia CLI replacing Go client"`

---

### Task 7: Migrate `tui/` to `crates/ktui` (`ktui`, HTTP/JSON + SSE, Remove Edge Arrows)

**Files:**
- Move: `git mv tui crates/ktui`
- Remove: `crates/ktui/build.rs`, `crates/ktui/Cargo.lock` (workspace uses root `Cargo.lock`)
- Modify: `Cargo.toml` (add `"crates/ktui"` to `members`)
- Modify: `crates/ktui/Cargo.toml` (rename package/bin to `ktui`; drop `tonic`, `prost`, `prost-types`, `tonic-prost`, `tonic-prost-build`; add `krakozhia-api`, `reqwest`, `eventsource-stream`, `futures-util`)
- Modify: `crates/ktui/src/lib.rs`, `crates/ktui/src/main.rs` (`--url` instead of `--grpc-url`, `ktui` binary/brand strings)
- Modify: `crates/ktui/src/api/{mod,client,error,types,url}.rs` (replace `pb::*` and `tonic` with `krakozhia_api` + `reqwest` + SSE reconnect; remove `GetPrompts` and `PromptsCatalog`; accept `https://` and `http://`, default `https://kb.lab.rustatian.me`, `KRAKOZHIA_URL`)
- Modify: `crates/ktui/src/state/*.rs` and `crates/ktui/src/runtime/*.rs` (use `krakozhia_api` types; remove dead `edge_pulse_phase` animation state if unused)
- Modify: `crates/ktui/src/ui/graph.rs` (remove animated edge pulse arrows; keep active node spinners and static directed edges) and other `ui/*.rs` references to `pb::*` or `krakozhia-tui`
- Modify: `crates/ktui/tests/render_views.rs` (update types and assert zero pulse arrow glyphs on running edges)

**Interfaces:**
- Consumes: `krakozhia_api` DTOs, `resolve_server_url`, HTTP/JSON + SSE contract from Task 4.
- Produces: Binary `ktui` with all 3 tabs (`Graph`, `Findings`, `Overview`), Design Doc modal, Prompts modal, keyboard/mouse handlers, Rex `OSC 7501` / `OSC 7577` / `rex open`, no animated edge pulse arrows, `https://kb.lab.rustatian.me` default URL.

- [ ] **Step 1: Move `tui/` to `crates/ktui`, remove `build.rs` and `crates/ktui/Cargo.lock`, update `Cargo.toml` files, and update `api/url.rs` + `ui/graph.rs` tests to expect `ktui`, `https://` support, and zero animated edge pulse arrows**
- [ ] **Step 2: Run `cargo test -p ktui` to verify initial compilation/test failures against removed `pb::*` and arrow assertions**
- [ ] **Step 3: Migrate `crates/ktui/src/` to `krakozhia_api`, `reqwest`, and `eventsource-stream`, delete `GetPrompts`/`PromptsCatalog`, and remove `edge_pulse_phase` / pulse arrow rendering in `ui/graph.rs`**
  - Keep active node spinners and static directed edges (`─`, `│`, `┐`, `└`, `→`). Remove the yellow moving triangle pulse markers (`▸`/`▶`) and `edge_pulse_phase()` calls.
  - Reuse `krakozhia_api::resolve_server_url` and `krakozhia_api::normalize_server_url` rather than duplicating URL rules.
- [ ] **Step 4: Run verification**
  - Run: `cargo fmt --check && cargo clippy -p ktui --all-targets -- -D warnings && cargo test -p ktui`
  - Expected: PASS with zero warnings.
- [ ] **Step 5: Commit**
  - Run: `git add -A Cargo.toml Cargo.lock tui crates/ktui && git commit -s -S -m "feat(ktui): migrate TUI to ktui over HTTP/SSE and remove edge arrows"`

---

### Task 8: Containers, BuildKit/Zot `Makefile`, Rust CI, Docs, and Legacy Go Removal

**Files:**
- Rewrite: `Dockerfile` (`krakozhia-server`, Rust `bookworm` builder -> `gcr.io/distroless/cc-debian12:nonroot`, `USER 65532:65532`, `EXPOSE 8080`, entrypoint `["/krakozhia-server"]`)
- Create: `deploy/docker/Dockerfile.worker-agy` (adapted from `1e6290d^1`: Rust `krakozhia-worker`, `AGY_VERSION=1.6.1-5833254750781440`, exact SHA-256 `773d7e6bdcd48d5d522e09ffa100b56d3247a95d570f41ad72fe4ce4dd2f963b`, `debian:bookworm-slim` with `ca-certificates git ripgrep tini`, no `go-modern-guidelines`, no `/home/worker/.agents/skills`, `USER 65532:65532`, `ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/krakozhia-worker"]`, `CMD ["--reviewers", "agy", "--work-root", "/work"]`)
- Create: `deploy/docker/Dockerfile.worker-codex` (adapted from `1e6290d^1`: Rust `krakozhia-worker`, `CODEX_TAG=rust-v0.179.0`, exact SHA-256s `8b465d21c85547983e2b4c789f5c05075b746fcff7cd67455b65481c78c93e74` and `38d6eed0a9bd7c7aad9d038c9a9c3bad36edf669b9523aec4723abef11b3763a`, no `go-modern-guidelines`, no `/home/worker/.agents/skills`, `HOME=/home/worker`, `CODEX_HOME=/home/worker/.codex`, `TMPDIR=/tmp`, `CMD ["--reviewers", "codex", "--work-root", "/work"]`)
- Rewrite: `.dockerignore` (exclude `target/`, `.git/`, `docs/`, `kb/`)
- Rewrite: `Makefile` (`build-push` via `docker buildx build --builder wodka --platform linux/amd64 --push` to `registry.lab.rustatian.me/krakozhia/{server,worker-agy,worker-codex}` tagged `sha-<short>`, `install` for `crates/cli` + `crates/ktui`, `sync-skills`, `test`)
- Rewrite: `.github/workflows/ci.yaml` (`rust-check` with `pgvector/pgvector:pg19` + `hooks-test` for `kb/hooks`)
- Modify: `README.md` and `skills/krakozhia/SKILL.md` (update for Rust workspace, `wodka` K8s/Zot, `https://kb.lab.rustatian.me`, `ktui`, no tokens/Compose/gRPC, untouched-file anchor rule)
- Delete: `main.go`, `main_test.go`, `go.mod`, `go.sum`, `.golangci.yml`, `buf.yaml`, `buf.gen.yaml`, `compose.yaml`, `scripts/start-workers.sh`, `internal/`, `proto/`, `skills/embed.go`

**Interfaces:**
- Consumes: working 5-crate Rust workspace from Tasks 1 to 7.
- Produces: self-contained Rust-only repository ready for BuildKit/Zot builds, CI, and PR 2 `infrastructure` cutover.

- [ ] **Step 1: Write `Dockerfile`, `deploy/docker/Dockerfile.worker-agy`, `deploy/docker/Dockerfile.worker-codex`, `.dockerignore`, `Makefile`, `.github/workflows/ci.yaml`, update `README.md` and `skills/krakozhia/SKILL.md`**
  - Verify worker Dockerfile SHA-256 values and URLs match `git show 1e6290d^1:deploy/docker/Dockerfile.worker-{agy,codex}` byte-for-byte.
  - Ensure `README.md` and `skills/krakozhia/SKILL.md` use ASD-STE100 English with zero em-dashes or en-dashes.
- [ ] **Step 2: Delete legacy Go, `proto/`, `buf`, `compose.yaml`, and `scripts/start-workers.sh` files**
  - Run `git rm -r main.go main_test.go go.mod go.sum .golangci.yml buf.yaml buf.gen.yaml compose.yaml scripts/start-workers.sh internal proto skills/embed.go` (and `rmdir scripts` if empty).
- [ ] **Step 3: Check Dockerfiles syntax / `hadolint` if available, run full workspace verification + dependency firewall check + leftover-file check**
  - Run:
    - `cargo fmt --check`
    - `cargo clippy --workspace --all-targets -- -D warnings`
    - `KRAKOZHIA_TEST_DSN=postgres://krakozhia:krakozhia@127.0.0.1:5433/krakozhia_test?sslmode=disable cargo test --workspace`
    - `python3 -m unittest discover -s kb/hooks -p 'test_*.py' -v`
    - `cargo tree -p krakozhia-worker -e normal` (no `sqlx`, `axum`, `rmcp`, `tree-sitter`, `ignore`, `ratatui`, `crossterm`)
    - `cargo tree -p krakozhia-server -e normal` (no `tree-sitter`, `ignore`, `ratatui`, `crossterm`)
    - `cargo tree -p krakozhia -e normal` (no `sqlx`, `temporalio-sdk`, `axum`, `rmcp`, `ratatui`, `crossterm`)
    - `cargo tree -p ktui -e normal` (no `tonic`, `prost`, `sqlx`, `temporalio-sdk`, `axum`, `rmcp`, `tree-sitter`, `ignore`)
    - Verify zero `.go`, `.proto`, `.binpb`, `compose.yaml`, `scripts/start-workers.sh` files remain tracked.
- [ ] **Step 4: Commit**
  - Run: `git add -A && git commit -s -S -m "chore: switch Dockerfiles, CI, and docs to Rust workspace and remove Go"`

---

### Task 9: Whole-Branch Two-Axis Local Review and Net-Less-Code Simplification

- [ ] **Step 1: Generate whole-branch diff (`main..HEAD`) in scratch directory**
- [ ] **Step 2: Run two parallel fresh read-only reviewers (`Model: "pro"`)**
  - Axis 1 (Standards, Security & Simplification): `rust-best-practices`, `rust-async-patterns`, `rust-c-rules`, `code-security`, `postgres-best-practices`, `temporal-developer` determinism, dead code, redundant guards, overengineering.
  - Axis 2 (Spec Compliance): verify full `main..HEAD` against `docs/superpowers/specs/2026-12-24-rust-k8s-krakozhia-design.md` PR 1 requirements and all Global Constraints.
- [ ] **Step 3: Validate findings on real code paths, apply one focused fix + simplification commit (`git commit -s -S`), and re-review the fix diff**
- [ ] **Step 4: Run final verification commands (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` with `KRAKOZHIA_TEST_DSN`, `kb/hooks` unittest, `git status --short`, signed commit check)**
