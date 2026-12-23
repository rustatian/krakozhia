# Local Docker Compose, Isolated Workers, and Rex TUI Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove GPUI and Kubernetes assets, simplify `krakozhia` for localhost Docker Compose, isolate native `agy` and `codex` reviewer workers completely from host skills and configs, add a `Makefile` helper, and build a self-contained Rust `ratatui` TUI designed for Rex 1.0.1.

**Architecture:** `compose.yaml` runs stock PostgreSQL 19, Temporal dev server (persistent SQLite), and `krakozhia serve` (no auth, plaintext gRPC/HTTP bound to `127.0.0.1`). Native macOS `krakozhia review worker` runs `agy` and `codex` inside isolated synthetic `HOME`/`CODEX_HOME` directories with no `$HOME` skill scanning and local read-only `--repo-root`/`--repo-map` resolution. The standalone `tui/` crate (`krakozhia-tui`) streams live updates over plaintext gRPC, renders an animated Review Graph and full review workbench, and integrates with Rex via `OSC 7501`, `OSC 7577`, and `rex open`.

**Tech Stack:** Go `1.27.5`, PostgreSQL `19`, Temporal SDK `v1.53.0`, Docker `29.10.2` / Compose `v5.8.1`, Rust `1.100.1` (edition `2024`), `ratatui 0.30.2`, `crossterm 0.29.0`, `tokio 1`, `tonic 0.14.11`, `prost 0.14.6`, `imara-diff 0.2`, `syntect 5.3.0`, `base64 0.23.1`, `sha2 0.11.3`, `clap 4.6.10`, Rex `1.0.1`.

**Spec:** [2026-12-23-local-compose-rex-tui-design.md](file:///Users/valery/projects/opensource/github/rustatian/krakozhia/docs/superpowers/specs/2026-12-23-local-compose-rex-tui-design.md)

## Global Constraints

- Target host: `darwin/arm64` with Docker Desktop `aarch64 linux`; CI runs Linux `amd64` and Windows for Go tests plus Linux for Rust `tui` checks.
- PostgreSQL 19 Docker image mounts data at `/var/lib/postgresql` (not `/var/lib/postgresql/data`); keep all 11 existing tables unchanged.
- Bind all published host ports in `compose.yaml` and standalone `krakozhia serve` defaults strictly to `127.0.0.1` (`5432`, `7233`, `8233`, `8080`, `9090`).
- Keep existing `proto/krakozhia/v1/*.proto` and `proto/krakozhia.binpb` contracts unchanged.
- Keep `internal/secrets` scanning before persisting diffs, design docs, notes, and messages.
- Do not add `workflow.GetVersion`, workflow patching, or mixed-version compatibility branches (`AGENTS.md`).
- Do not pass `--settings '{"disableAllHooks":true,"pluginsDisabled":true}'` to `agy` (`agy 1.6.3` rejects both keys as `unknown setting`).
- Follow `go-rules` + `use-modern-go` (run `sh ~/.agents/skills/use-modern-go/scripts/run-tool.sh list --file-path <file>` before editing Go), `rust-c-rules` + `rust-best-practices` + `rust-async-patterns` (read before editing Rust), and `docs-and-pr-rules` (single-line Markdown bullets/paragraphs, simple POSIX `sh` and `Makefile`, no em-dashes or en-dashes).
- Write all English prose, docs, and commit messages in ASD-STE100 Simplified Technical English; use `git commit -s -S` with zero AI attribution.
- Leave remote Kubernetes deployment and `rustatian/infrastructure` untouched (Option 1 local fresh start).

## Review Focus

- `codex` or `agy` atomically renames a refreshed auth file over an isolated auth symlink -> worker must detect the regular file replacing the symlink, atomically copy refreshed bytes back to the host auth path with mode `0600`, and restore the symlink (pinned in Task 2 `isolate_test.go`).
- `krakozhia` CLI runs with zero config file and zero env vars, or with a legacy `config.json` containing `"token"` -> must default to `http://127.0.0.1:8080` and `grpc://127.0.0.1:9090` without failing on missing or legacy token (pinned in Task 1 `cli_test.go`).
- `OSC7577_TOKEN` leaking into child processes (`rex open`) or emitting `clear=1` on `SIGTERM`/`SIGHUP` -> startup must capture and unset `OSC7577_TOKEN` before spawning any child, and only clean `q` exit emits `clear=1` (pinned in Task 4 `rex.rs`).
- Review Graph rendered on a narrow `80x24` terminal, with empty legacy `graph_edges`, or with cyclic edges -> layout must never panic, must fall back to ordered columns, and must clamp scroll/area bounds safely (pinned in Task 5 `state/graph.rs` and Task 6 `tests/render_views.rs`).
- TUI animation loop burning CPU while idle or crashing on gRPC disconnect -> tick interval must return `85ms` only while `has_active_audit()` is true and `1000ms` otherwise, and watch streams must reconnect with `500ms..10s` backoff (pinned in Task 4 `api/client.rs` and Task 5 `state/app.rs`).

---

### Task 1: Local No-Security Go Backend, `healthcheck`, `/reviews/{id}`, and Local CLI Defaults

**Files:**
- Modify: `main.go`, `main_test.go`
- Modify: `internal/server/server.go`, `internal/server/server_test.go`
- Modify: `internal/grpcserver/server.go`, `internal/grpcserver/server_test.go`
- Delete: `internal/grpcserver/tls.go`, `internal/grpcserver/tls_test.go`
- Modify: `internal/httpx/httpx.go`, `internal/httpx/httpx_test.go`
- Modify: `internal/cli/root.go`, `internal/cli/clibase/config.go`, `internal/cli/cli_test.go`, `internal/cli/help_test.go`
- Modify: `internal/apiclient/client.go`, `internal/apiclient/client_test.go`
- Modify: `internal/workerenv/env.go`, `internal/workerenv/env_test.go`

**Interfaces:**
- Consumes: existing `internal/store`, `internal/reviewsvc`, `internal/eventbus`, `internal/reviewwf`, `internal/gen/krakozhia/v1`.
- Produces:
  - `server.Config` without `Token`; `server.Handler()` serves `GET /healthz`, `GET /metrics`, `/mcp` (no auth), and `GET /reviews/{id}` (HTTP 200 `text/plain; charset=utf-8`, body `Open this review in Rex: krakozhia-tui <id>\n`).
  - `grpcserver.Config` without `Token` or `TLSCredentials`; single plaintext listener without auth interceptors.
  - `httpx.DefaultPublicURL = "http://127.0.0.1:8080"`; `clibase.DefaultURL = "http://127.0.0.1:8080"`, `clibase.DefaultGRPCURL = "grpc://127.0.0.1:9090"`.
  - `clibase.LoadConfig() (Config, error)` succeeds with no config file and no env vars, and ignores any legacy `"token"` key in JSON.
  - `krakozhia healthcheck [--url URL]` (default `http://127.0.0.1:8080/healthz`): exits `0` on HTTP `200`, exits `1` otherwise.
  - `main.go` standalone defaults: `KRAKOZHIA_LISTEN=127.0.0.1:8080`, `KRAKOZHIA_GRPC_LISTEN=127.0.0.1:9090`, no `KRAKOZHIA_API_TOKEN`, no `KRAKOZHIA_GRPC_TLS_*`, no `KRAKOZHIA_GRPC_INTERNAL_LISTEN`.
  - `apiclient.New(target string, opts ...Option) (*Client, error)` (drops mandatory token arg; keeps `token` optional or removed cleanly across all callers). Note: check callers of `apiclient.New` in `internal/cli/clibase/env.go` and tests so every caller compiles.

- [ ] **Step 1: Load `go-rules` and run `use-modern-go` `list` on target Go files**
  - Read `~/.agents/skills/go-rules/SKILL.md` and run `sh ~/.agents/skills/use-modern-go/scripts/run-tool.sh list --file-path main.go`.
- [ ] **Step 2: Write failing tests first**
  - `internal/server/server_test.go`: replace `TestBearerAuth` with `TestMCPAndReviewLinkWithoutAuth` asserting `GET /reviews/rev_1` returns `200` with body containing `krakozhia-tui rev_1` and `/mcp` accepts requests without `Authorization`; update `TestPublicURLPreservedThroughConstructors` to expect `http://127.0.0.1:8080/reviews/rev_1`.
  - `internal/grpcserver/server_test.go`: replace `TestAuthUnaryAndStream` with `TestUnaryAndStreamWithoutAuth` asserting `GetMeta` and `WatchReviewEvents` succeed with empty metadata.
  - `internal/httpx/httpx_test.go`: update `TestNormalizePublicURL` and `TestEntityURL` to assert `DefaultPublicURL` is `http://127.0.0.1:8080` and `EntityURL("", "reviews/", "rev_1")` returns `http://127.0.0.1:8080/reviews/rev_1`.
  - `internal/cli/cli_test.go`: replace token-required assertions in `TestConfigValidation` with table cases proving missing config file + empty env returns `DefaultURL` / `DefaultGRPCURL`, and legacy `config.json` with `"token": "old"` parses without error.
  - `internal/cli/help_test.go`: add `TestHealthcheckCommand` using `httptest.NewServer` (200 -> nil err, 503 -> error), and update help assertions to drop `KRAKOZHIA_API_TOKEN` and `KRAKOZHIA_GRPC_INTERNAL_LISTEN`.
  - `main_test.go`: delete `TestLoadGRPCTLSCredentials` and `TestDualGRPCListenersTLSAndInternalPlaintext`, update `TestValidateServeOptions` and `TestNormalizePublicAndHTTPURL` for single plaintext listener and `http://127.0.0.1:8080` default.
  - `internal/apiclient/client_test.go`: update `TestClientBaseURLDefaults`, `TestClientAuthAndErrorMapping` (assert no Bearer header required), and remove `TestNewTLSDialAndRPC`.
- [ ] **Step 3: Run targeted tests to confirm failure**
  - Run: `go test ./internal/server ./internal/grpcserver ./internal/httpx ./internal/cli ./internal/apiclient .`
  - Expected: FAIL on new assertions and missing `healthcheck` command.
- [ ] **Step 4: Implement minimal Go backend and CLI simplifications**
  - Remove `Token` and `requireAuth` from `internal/server/server.go`; register `GET /reviews/{id}` with `r.PathValue("id")` returning `200` `text/plain` `Open this review in Rex: krakozhia-tui <id>\n` (validate non-empty ID with `400` if blank).
  - Delete `internal/grpcserver/tls.go` and `internal/grpcserver/tls_test.go`; remove `Token`, `TLSCredentials`, `unaryAuthInterceptor`, `streamAuthInterceptor`, and `authorizeMethod` from `internal/grpcserver/server.go`.
  - Update `internal/httpx/httpx.go` `DefaultPublicURL` to `"http://127.0.0.1:8080"`.
  - Update `main.go`: remove `KRAKOZHIA_API_TOKEN`, `KRAKOZHIA_GRPC_TLS_*`, `KRAKOZHIA_GRPC_INTERNAL_LISTEN`, `grpcListenerPair`, and `loadGRPCTLSCredentials`; bind one plaintext gRPC listener defaulting to `127.0.0.1:9090` and HTTP listener defaulting to `127.0.0.1:8080`; drop `KRAKOZHIA_API_TOKEN` from `internal/workerenv/env.go`.
  - Update `internal/cli/clibase/config.go`, `internal/cli/clibase/env.go`, `internal/apiclient/client.go`, and `internal/cli/root.go` (add `healthcheck` subcommand using `http.Client{Timeout: 3 * time.Second}` and update `serve` help text).
  - Note: in `internal/apiclient/client.go`, keep `ValidateGRPCURL` accepting `grpc://`, `h2c://`, `http://`, `passthrough:///`, `unix:`, and bare `host:port` (update TLS expectations for remote `https://`/`grpcs://` if kept for parser compatibility, or keep TLS optional in `apiclient` while removing mandatory Bearer metadata).
- [ ] **Step 5: Run full Go verification**
  - Run: `go vet ./... && go test -race ./...`
  - Expected: PASS (exit `0`).
- [ ] **Step 6: Commit**
  - Run: `git add -A && git commit -s -S -m "refactor(server,cli): remove remote auth, TLS, and dual listeners for localhost use"`

---

### Task 2: Complete Subprocess Isolation for `worker-agy` and `worker-codex` + Local `--repo-root`

**Files:**
- Create: `internal/reviewworker/isolate.go`, `internal/reviewworker/isolate_test.go`
- Delete: `internal/reviewworker/repo_overlay.go`, `internal/reviewworker/repo_overlay_test.go`
- Modify: `internal/workerskills/skills.go`, `internal/workerskills/skills_test.go`
- Modify: `internal/reviewworker/worker.go`, `internal/reviewworker/runner.go`, `internal/reviewworker/worker_test.go`
- Modify: `internal/cli/review/review.go`, `internal/cli/help_test.go`, `internal/reviewwf/prompts.go`, `internal/workerenv/env_test.go`

**Interfaces:**
- Consumes: Task 1 `internal/workerenv`, `internal/safefs`, `internal/workerskills`.
- Produces:
  - `workerskills.DefaultHostSkillRoots(extraDirs []string) []HostSkillRoot` returning only trimmed non-empty `extraDirs` (no `~/.agents/skills`, `~/.gemini/config/skills`, or `~/.codex/skills`).
  - `type IsolatedReviewerHome struct { ... }` with:
    - `PrepareIsolatedReviewerEnv(workRoot, hostHome, reviewer string) (*IsolatedReviewerHome, error)` (creates `<workRoot>/_isolated_home/agy` or `<workRoot>/_isolated_home/codex`, symlinks only `~/.gemini/antigravity-cli/antigravity-oauth-token` for `agy` or `~/.codex/auth.json` + `~/.codex/auth.json.lock` for `codex` when present on host, creates worker-private `sessions/` dir for `codex`, returns `Env []string` with `HOME`, `XDG_CONFIG_HOME` or `CODEX_HOME`).
    - `(*IsolatedReviewerHome).SyncBackAuth() error` (checks `os.Lstat` on each tracked isolated auth path; if replaced by a regular file via atomic rename, atomically writes bytes back to the host auth path with mode `0600` and restores the symlink).
    - `(*IsolatedReviewerHome).CodexProfileDir() string` (returns isolated `CODEX_HOME` so `ensureCodexEffortProfile` writes `krakozhia-<effort>.config.toml` inside isolated `CODEX_HOME`, never `~/.codex/`).
  - `resolveLocalRepoDir(project string, repoMap map[string]string, repoRoots []string) string` (checks `repoMap[project]` first, then `<root>/<project>` for each root in `repoRoots`, verifying directory exists and rejecting traversal names).
  - `krakozhia review worker`: repeatable `--repo-root` flag; removes `KRAKOZHIA_WORKER_GITHUB_TOKEN` and `KRAKOZHIA_WORKER_GITHUB_TOKENS`.
  - `buildReviewerCommandArgs`: passes `--ignore-user-config --ignore-rules` to both `codex exec` and `codex exec resume`; does NOT pass `--settings` to `agy`.

- [ ] **Step 1: Write failing tests first**
  - `internal/workerskills/skills_test.go`: add `TestDefaultHostSkillRootsIgnoresHome` asserting `DefaultHostSkillRoots(nil)` returns empty slice and `DefaultHostSkillRoots([]string{" /custom ", ""})` returns only `"/custom"`.
  - `internal/reviewworker/isolate_test.go`: flat table-driven tests covering:
    - `agy` isolation creates empty `.gemini/config/`, links only `antigravity-oauth-token`, omits host `AGENTS.md`/`rules`/`plugins`/`hooks.json`/`skills.json`/`mcp_config.json`/`.agents/skills`, sets `HOME` and `XDG_CONFIG_HOME`.
    - `codex` isolation creates private `.codex/sessions/`, links only `auth.json` (and `auth.json.lock` if present), omits host `AGENTS.md`/`config.toml`/`hooks.json`/`plugins`/`skills`, sets `HOME` and `CODEX_HOME`.
    - Atomic token rotation: replace isolated `auth.json` symlink with a regular file containing `"refreshed-token"`, call `SyncBackAuth()`, assert host `auth.json` contains `"refreshed-token"` with mode `0600`, and assert isolated `auth.json` is once again a symlink pointing to host `auth.json`.
    - Missing symlink restoration: remove isolated `auth.json`, call `PrepareIsolatedReviewerEnv`, assert symlink is restored.
    - `resolveLocalRepoDir` prefers `--repo-map`, falls back to `--repo-root/<project>`, ignores missing dir, and rejects `project` containing `..` or `/`.
  - `internal/reviewworker/worker_test.go`: update `buildReviewerCommandArgs` tests to assert `--ignore-user-config` and `--ignore-rules` appear on both `codex exec` and `codex exec resume`, and `--settings` never appears on `agy`; remove `repo_overlay` and `KRAKOZHIA_WORKER_GITHUB_TOKEN` assertions.
  - `internal/cli/help_test.go`: replace `KRAKOZHIA_WORKER_GITHUB_TOKEN` assertion with `--repo-root`.
- [ ] **Step 2: Run targeted tests to confirm failure**
  - Run: `go test ./internal/workerskills ./internal/reviewworker ./internal/cli`
  - Expected: FAIL with undefined `PrepareIsolatedReviewerEnv` / `resolveLocalRepoDir` and old `DefaultHostSkillRoots` behavior.
- [ ] **Step 3: Implement isolation, remove `repo_overlay`, and wire `--repo-root`**
  - Update `workerskills.DefaultHostSkillRoots` in `internal/workerskills/skills.go` to return only trimmed non-empty `extraDirs`.
  - Delete `internal/reviewworker/repo_overlay.go` and `internal/reviewworker/repo_overlay_test.go`.
  - Create `internal/reviewworker/isolate.go` implementing `IsolatedReviewerHome`, `PrepareIsolatedReviewerEnv`, `SyncBackAuth`, `CodexProfileDir`, and `resolveLocalRepoDir`. Use `safefs.WriteFileAtomic` for host auth write-back (`0600`).
  - Update `internal/reviewworker/runner.go` and `internal/reviewworker/worker.go`: wire `PrepareIsolatedReviewerEnv`, defer `SyncBackAuth()`, write Codex profiles into `iso.CodexProfileDir()`, pass `iso.Env` into `workerenv.Filter`, add `--ignore-user-config --ignore-rules` on `codex exec` and `codex exec resume`, replace `materializeGitHubRepoOverlay` with `resolveLocalRepoDir`, remove `repoFetchConfig`/`GitHubToken`/`GitHubOwnerTokens`, and add `RepoRoots []string` to `Config`.
  - Update `internal/cli/review/review.go` (add repeatable `--repo-root` flag, drop `KRAKOZHIA_WORKER_GITHUB_TOKEN*`), `internal/reviewwf/prompts.go` (remove remote base-overlay wording if needed), and `internal/workerenv/env_test.go`.
- [ ] **Step 4: Run Go verification**
  - Run: `go vet ./... && go test -race ./internal/workerskills ./internal/reviewworker ./internal/reviewwf ./internal/workerenv ./internal/cli/...`
  - Expected: PASS (exit `0`).
- [ ] **Step 5: Commit**
  - Run: `git add -A && git commit -s -S -m "feat(worker): isolate agy and codex subprocesses and add local repo-root resolution"`

---

### Task 3: Local Docker Compose, Multi-Arch Dockerfile, Worker Helper, and Root `Makefile`

**Files:**
- Create: `compose.yaml`, `scripts/start-workers.sh`, `Makefile`
- Modify: `Dockerfile`, `.dockerignore`
- Delete: `deploy/k8s/`, `deploy/systemd/`, `deploy/docker/Dockerfile.worker-agy`, `deploy/docker/Dockerfile.worker-codex`

**Interfaces:**
- Consumes: Task 1 `krakozhia healthcheck` and single plaintext listeners (`:8080`, `:9090`); Task 2 `krakozhia review worker --repo-root --work-root`.
- Produces:
  - `compose.yaml` with `postgres` (`postgres:19`, `pgdata:/var/lib/postgresql`, `127.0.0.1:5432:5432`), `temporal` (`temporalio/temporal`, `server start-dev --ip 0.0.0.0 --db-filename /data/temporal.db`, `temporaldata:/data`, `127.0.0.1:7233:7233`, `127.0.0.1:8233:8233`), `krakozhia` (build `.`, `depends_on` both healthy, `127.0.0.1:8080:8080`, `127.0.0.1:9090:9090`, healthcheck `["CMD", "/krakozhia", "healthcheck"]`, env per spec Section A).
  - Multi-arch `Dockerfile` using `ARG TARGETARCH` (`GOOS=linux GOARCH=${TARGETARCH}`) and exposing `8080` and `9090` only.
  - `scripts/start-workers.sh` (POSIX `sh`, `set -eu`): sets `WORK_ROOT="${KRAKOZHIA_WORK_ROOT:-${XDG_STATE_HOME:-$HOME/.local/state}/krakozhia/worker}"`, parses colon-separated `KRAKOZHIA_REPO_ROOTS` into `--repo-root` args without bash arrays, and `exec krakozhia review worker --workflow-worker=false --reviewers agy,codex --work-root "$WORK_ROOT" ... "$@"`.
  - Root `Makefile` (POSIX `sh` recipes, `.PHONY` declared) with targets: `deploy`, `up`, `redeploy`, `sync-skills`, `workers`, `tui`, `down`, `logs`, `test`, plus a brief `wait-healthy` shell check polling `http://127.0.0.1:8080/healthz` up to 30 times.

- [ ] **Step 1: Delete Kubernetes, systemd, and remote worker Dockerfiles**
  - Run: `git rm -r deploy/k8s deploy/systemd deploy/docker`
- [ ] **Step 2: Update `Dockerfile` and `.dockerignore`**
  - Set `ARG TARGETARCH` in `Dockerfile` build stage, compile with `GOOS=linux GOARCH=${TARGETARCH}`, expose `8080 9090`.
  - Replace `desktop/` with `tui/` in `.dockerignore`.
- [ ] **Step 3: Create `compose.yaml`, `scripts/start-workers.sh`, and `Makefile`**
  - Ensure `scripts/start-workers.sh` is `chmod +x`.
  - Ensure `Makefile` targets:
    - `deploy`: `up`, wait for `/healthz`, `sync-skills`, `go install .`, `cargo install --path tui`.
    - `redeploy`: `docker compose up -d --build krakozhia`, wait for `/healthz`, `sync-skills`, `go install .`, `cargo install --path tui`.
    - `up`: `docker compose up -d --build`.
    - `sync-skills`: `sh kb/sync-review-skills.sh`.
    - `workers`: `sh scripts/start-workers.sh`.
    - `tui`: `krakozhia-tui`.
    - `down`: `docker compose down`.
    - `logs`: `docker compose logs -f`.
    - `test`: Go race tests + Rust `tui` fmt/clippy/test + Python hook tests.
- [ ] **Step 4: Validate Compose, shell script, and Makefile syntax**
  - Run: `docker compose config -q && sh -n scripts/start-workers.sh && make -n deploy redeploy sync-skills workers tui down logs test`
  - Expected: exit `0` with no errors or warnings.
- [ ] **Step 5: Commit**
  - Run: `git add -A && git commit -s -S -m "feat(deploy): replace Kubernetes manifests with local Docker Compose and Makefile helper"`

---

### Task 4: Rust TUI Foundation — `tui/` Crate, Plaintext gRPC Client, Diff Engine, and Rex Protocol

**Files:**
- Create: `tui/Cargo.toml`, `tui/build.rs`, `tui/src/lib.rs`
- Create: `tui/src/api/{mod.rs,client.rs,error.rs,types.rs,url.rs}`
- Create: `tui/src/diff/{mod.rs,model.rs,unified.rs,highlight.rs}`
- Create: `tui/src/rex.rs`

**Interfaces:**
- Consumes: `../proto/krakozhia.binpb`; pure logic patterns from `desktop/src/api/{client,error,ops,reviews,url}.rs` and `desktop/src/ui/code_diff/{model,unified_fallback,state}.rs` (still present until Task 7 deletes `desktop/`).
- Produces:
  - `ApiError` enum (`InvalidUrl`, `Transport`, `Status`, `Io`).
  - `resolve_grpc_url(cli_override: Option<&str>) -> Result<String, ApiError>` (order: `cli_override` -> `KRAKOZHIA_GRPC_URL` -> `config.json` -> `"http://127.0.0.1:9090"`).
  - `ApiClient` (plaintext `tonic` + `gzip`, 64 MiB limit, 10s unary/connect timeout, 30s/10s keepalive, no Bearer interceptor) exposing `get_meta`, `get_prompts`, `watch_workspace`, `watch_review_events`, `list_reviews`, `get_review`, `get_review_file`, `compare_review_file`, `set_review_file_viewed`, `update_review_status`, `delete_review`, `create_review_comment`, `update_review_comment_status`, `start_review_audit`, `cancel_review_audit`, `retry_review_audit_run`, `get_review_audit_prompts`, `ask_review_finding`, `set_review_finding_decision`, `stage_confirmed_findings`, `submit_review_fix_plan`.
  - Stream loop with `DEFAULT_INITIAL_BACKOFF = 500ms`, `MAX_RECONNECT_BACKOFF = 10s`, `STREAM_HEALTHY_RESET_AFTER = 5s`.
  - `DiffDocument`, `DiffLine`, `DiffLineKind`, `DiffLineSpan`, `DisplayRow`, `build_diff_from_review(&ReviewFile) -> Option<DiffDocument>`, `build_diff_from_compare(&CompareFileResult) -> Option<DiffDocument>`, `parse_unified_diff(...) -> Option<DiffDocument>`, `build_folded_rows(doc: &DiffDocument, context_lines: Option<usize>, expanded: &HashSet<FoldKey>) -> Vec<DisplayRow>`, `SyntaxHighlighter` (`syntect` with plain-text fallback).
  - `RexStatusState` (`Idle`, `Working { progress: Option<u8> }`, `Blocked { kind: RexBlockedKind }`, `Done`, `Error`, `Clear`), `RexStatusReport`, `format_osc_7501(report: &RexStatusReport) -> String` (base64 UTF-8 title/msg with control chars stripped, `<= 4096` bytes), `RexResumeToken::take_from_env() -> Option<RexResumeToken>` (reads and immediately calls `remove_var("OSC7577_TOKEN")`), `RexResumeToken::format_osc_7577(&self, pid: u32, unix_secs: u64, argv: &[&str], cwd: Option<&str>) -> String`, `RexResumeToken::format_clear(&self, pid: u32, unix_secs: u64) -> String`, `open_external_url(url: &str) -> Result<(), std::io::Error>` (`rex open` when `REX_BLOCK` is set, else `open`).
  - Named structs instead of opaque tuples (`rust-c-rules`). Clippy lints enabled in `tui/Cargo.toml`: `all = warn`, `large_enum_variant = warn`, `needless_collect = warn`, `redundant_clone = warn`.

- [ ] **Step 1: Read Rust skills**
  - Read `~/.agents/skills/rust-c-rules/SKILL.md`, `~/.agents/skills/rust-best-practices/SKILL.md` (chapters 1, 2, 4, 5), and `~/.agents/skills/rust-async-patterns/SKILL.md` (`references/details.md`).
- [ ] **Step 2: Scaffold `tui/Cargo.toml`, `tui/build.rs`, and failing unit tests**
  - `tui/Cargo.toml` pins exact crates from spec (`ratatui = "0.30.2"`, `crossterm = "0.29.0"`, `tonic = { version = "0.14.11", features = ["gzip"] }`, `tonic-prost = "0.14.11"`, `prost = "0.14.6"`, `prost-types = "0.14.6"`, `imara-diff = "0.2"`, `syntect = "5.3.0"`, `base64 = "0.23.1"`, `sha2 = "0.11.3"`, `clap = { version = "4.6.10", features = ["derive"] }`, `serde`, `serde_json`, `thiserror = "2"`, `anyhow = "1"`, `tokio`, `tracing`, `tracing-subscriber`, dev-dep `tempfile = "3"`, `tokio-stream = "0.1"`).
  - Write unit tests for:
    - `api::url`: default `http://127.0.0.1:9090`, `grpc://`/`http://` rewrite, rejects userinfo/query/path/port `0`, CLI override > env > config > default.
    - `api::client`: backoff doubling `500ms -> 1s -> 2s -> ... -> 10s`, resets only after `healthy_reset_after`, stops on `TerminalItem`.
    - `diff`: snapshot histogram diff, inline word diff, unified fallback (multi-file boundary, no-newline marker, zero-count hunk), folding (`MIN_FOLD_LINES = 3`, expanded fold key), `syntect` unknown extension fallback.
    - `rex`: `OSC 7501` strips control chars, base64-encodes `title`/`msg`, omits `progress` when `None`, enforces `4096`-byte limit; `OSC 7577` computes exact SHA-256 `mac=<64-hex>` of `<body>:<token>` last, `format_clear` emits `clear=1` without `argv`, `take_from_env` removes `OSC7577_TOKEN` from env.
- [ ] **Step 3: Run `cargo test` to confirm failure**
  - Run: `cargo test --manifest-path tui/Cargo.toml`
  - Expected: FAIL until modules are implemented.
- [ ] **Step 4: Implement `api`, `diff`, and `rex` modules cleanly**
  - Avoid `unwrap`/`expect` in production paths (`thiserror` for crate errors).
  - Do not copy any GPUI or Keychain or Bearer token code.
- [ ] **Step 5: Verify fmt, clippy, and tests**
  - Run: `cargo fmt --manifest-path tui/Cargo.toml --check && cargo clippy --manifest-path tui/Cargo.toml --all-targets -- -D warnings && cargo test --manifest-path tui/Cargo.toml`
  - Expected: PASS (exit `0`).
- [ ] **Step 6: Commit**
  - Run: `git add tui && git commit -s -S -m "feat(tui): add Rust TUI foundation with gRPC client, diff engine, and Rex protocols"`

---

### Task 5: Rust TUI State Machine, DAG Layout, Action Guards, and Adaptive Animation Engine

**Files:**
- Create: `tui/src/state/{mod.rs,app.rs,inbox.rs,detail.rs,graph.rs,guards.rs}`

**Interfaces:**
- Consumes: Task 4 `api::types::*`, `diff::*`, `rex::RexStatusReport`.
- Produces:
  - `Route::{Inbox, Detail { review_id: String }}`, `DetailTab::{Graph, Findings, Changes, OverviewDiscussion}`, `InboxStatusFilter::{Active, Open, Changes, Approved, Archived, Draft, All}` (all 7 tabs), `ModalState`, `ToastState`, `ComposerState`.
  - `AnimClock` with `tick(&mut self)`, `tick_interval(&self, has_active_audit: bool) -> Duration` (`85ms` when active, `1000ms` when idle), `spinner_char(&self) -> char` (Braille cycle), `edge_pulse_phase(&self) -> usize`.
  - `GraphColumn`, `GraphNodeView`, `GraphEdgeView`, `GraphLayout`, `build_review_graph_layout(audit: &ReviewAuditDetail) -> GraphLayout` (orders by `gate` -> `planner`/`codex:full` -> `specialists` -> `synthesizer`, handles cyclic edges via DFS back-edge detection, handles empty legacy `graph_edges`, never panics on empty runs).
  - All 7 guards matching `desktop/src/ui/review/badges.rs` and `desktop/src/api/reviews.rs`: `approve_disabled_reason`, `can_approve_summary`, `is_blocking_audit_status`, `is_terminal_audit_status`, `is_actionable_finding`, `can_retry_in_audit`, `can_interact_with_fix_queue`.
  - `AppState` event/action reducers: `apply_workspace_snapshot`, `apply_workspace_delta`, `apply_review_detail`, `apply_review_stream_item`, `has_active_audit`, `has_unsaved_drafts`, `derive_rex_status(&self) -> RexStatusReport`.

- [ ] **Step 1: Write failing unit tests in `tui/src/state/`**
  - Test all 7 guard functions across full precedence tables (matching `badges.rs` order: older revision -> draft -> archived -> open comments -> blocking audit).
  - Test `build_review_graph_layout` for standard graph, tiny-diff graph, legacy empty `graph_edges`, cyclic edges, and empty `runs`.
  - Test `AnimClock::tick_interval`: `true -> 85ms`, `false -> 1000ms`; spinner advances across ticks; edge pulse wraps cleanly.
  - Test `AppState` auto-selects `DetailTab::Graph` when active revision has an active audit, tracks all 7 `InboxStatusFilter` tabs, sets `has_unsaved_drafts`, handles `review.deleted` by returning to `Route::Inbox`, and emits expected `RexStatusReport` transitions (`Working(progress)`, `Blocked(Permission)`, `Error`, `Done`, `Idle`).
- [ ] **Step 2: Run tests to confirm failure**
  - Run: `cargo test --manifest-path tui/Cargo.toml state::`
  - Expected: FAIL with missing modules/functions.
- [ ] **Step 3: Implement `tui/src/state/*.rs`**
  - Keep state transitions pure and synchronous so tests need no terminal or Tokio server.
- [ ] **Step 4: Verify fmt, clippy, and tests**
  - Run: `cargo fmt --manifest-path tui/Cargo.toml --check && cargo clippy --manifest-path tui/Cargo.toml --all-targets -- -D warnings && cargo test --manifest-path tui/Cargo.toml`
  - Expected: PASS (exit `0`).
- [ ] **Step 5: Commit**
  - Run: `git add tui && git commit -s -S -m "feat(tui): add TUI state machine, DAG layout, approval guards, and animation clock"`

---

### Task 6: Rust TUI Views, Modals, and `krakozhia-tui` Runtime Entrypoint

**Files:**
- Create: `tui/src/ui/{mod.rs,theme.rs,inbox.rs,header.rs,graph.rs,findings.rs,changes.rs,overview.rs,modals.rs}`
- Create: `tui/src/main.rs`
- Create: `tui/tests/render_views.rs`

**Interfaces:**
- Consumes: Task 4 `ApiClient`, `DiffDocument`/`SyntaxHighlighter`, `RexResumeToken`/`format_osc_7501`/`open_external_url`; Task 5 `AppState`, `GraphLayout`, `AnimClock`, guards.
- Produces:
  - `pub fn render(frame: &mut Frame<'_>, state: &AppState, highlighter: &SyntaxHighlighter)` rendering every view and modal cleanly at `80x24` and larger.
  - `krakozhia-tui [--grpc-url URL] [review-id]` binary with:
    - Terminal raw-mode + alternate-screen guard (`Drop` restores terminal on exit and panic hook restores terminal before panic output).
    - `tokio::select!` loop driving crossterm keyboard/resize events, `WatchWorkspace`, `WatchReviewEvents`, unary RPC result channel, adaptive `AnimClock` timer (`85ms` active / `1000ms` idle), `OSC 7501` emission on state changes only, and `OSC 7577` emission on route changes (calling `format_clear` on clean `q` exit only; on `SIGTERM`/`SIGHUP` restores terminal and preserves the resume record).

- [ ] **Step 1: Write failing `TestBackend` rendering tests in `tui/tests/render_views.rs`**
  - Render Inbox (`80x24` and `160x45`) verifying all 7 tab labels, running spinner row, open comment badge, and filter prompt.
  - Render `1:Graph` at `80x24` (verify no panic + scrollable/clamped output) and `160x45` across two animation ticks verifying spinner char and edge pulse marker advance on active nodes/edges while completed/skipped nodes stay static.
  - Render `2:Findings` verifying `triage_summary_md`, node filter pills, hidden toggle, finding detail, and sticky fix-queue bar.
  - Render `3:Changes` verifying compacted file tree, highlighted diff lines, inline comment card, and viewed marker.
  - Render `4:Overview & Discussion` verifying summary, tests table, reading order, comment thread, and reply composer.
  - Render modals: design doc, audit prompts, delete confirm, unsaved draft guard, and help overlay.
- [ ] **Step 2: Run tests to confirm failure**
  - Run: `cargo test --manifest-path tui/Cargo.toml --test render_views`
  - Expected: FAIL with missing `ui::render`.
- [ ] **Step 3: Implement `tui/src/ui/*.rs` and `tui/src/main.rs`**
  - Implement all keybindings specified in the spec (`a`, `R`, `A`, `D`, `u`, `x`, `o`, `p`, `1..4`, `/`, `Enter`, `r`, `f` queue fix, `s` skip, `0` reset, `S` stage confirmed, `F` submit fix plan, `m`, `g`, `v`, `i`, `n`/`N`, `d`, `e`, and `q` quit with unsaved-draft guard; using `f` instead of `q` for queue fix prevents colliding with global `q` quit).
  - Ensure `unsafe` is avoided; use `tokio::signal::unix::{signal, SignalKind}` for `SIGTERM`/`SIGHUP`.
  - Keep `RexResumeToken::take_from_env()` before spawning any Tokio worker tasks or `rex open`.
- [ ] **Step 4: Verify fmt, clippy, and tests**
  - Run: `cargo fmt --manifest-path tui/Cargo.toml --check && cargo clippy --manifest-path tui/Cargo.toml --all-targets -- -D warnings && cargo test --manifest-path tui/Cargo.toml`
  - Expected: PASS (exit `0`).
- [ ] **Step 5: Commit**
  - Run: `git add tui && git commit -s -S -m "feat(tui): implement Rex TUI views, animated Review Graph, and runtime loop"`

---

### Task 7: Remove GPUI (`desktop/`), Update CI, Workstation Rules, Docs, SVG, and Local Cutover

**Files:**
- Delete: `desktop/`
- Modify: `.github/workflows/ci.yaml`
- Modify: `/Users/valery/.gemini/config/rules/workstation.md` (external workstation rule file, outside Git)
- Modify: `README.md`, `skills/krakozhia/SKILL.md`, `docs/diagrams/architecture.svg`
- Local runtime updates (outside Git): `/Users/valery/.gemini/config/mcp_config.json`, local CLI `config.json` (if present)

**Interfaces:**
- Consumes: Tasks 1 through 6.
- Produces:
  - Repository free of all GPUI, Kubernetes, systemd, and remote worker Dockerfile assets.
  - CI runs Go (`lint`, `proto`, `test`, `test-windows`) and Rust (`tui`: `fmt --check`, `clippy --all-targets -- -D warnings`, `test`); GHCR `image` job removed.
  - Live local Docker Compose stack running on `127.0.0.1` (`5432`, `7233`, `8233`, `8080`, `9090`), 35 review skills synced, `krakozhia` and `krakozhia-tui` installed, MCP pointed at `http://127.0.0.1:8080/mcp` (no Bearer header).

- [ ] **Step 1: Delete `desktop/`**
  - Run: `git rm -r desktop`
- [ ] **Step 2: Update CI, workstation rule, README, `SKILL.md`, and `architecture.svg`**
  - `.github/workflows/ci.yaml`: drop `image` job, add `tui` job (`ubuntu-latest`, `dtolnay/rust-toolchain@stable` with `rustfmt`/`clippy`, `cargo fmt --manifest-path tui/Cargo.toml --check`, `cargo clippy --manifest-path tui/Cargo.toml --all-targets -- -D warnings`, `cargo test --manifest-path tui/Cargo.toml`).
  - `/Users/valery/.gemini/config/rules/workstation.md`: remove the `krakozhia` GHCR/ArgoCD rollout bullet (keep Windows `winvm` and Rapira `maindev` rules).
  - `README.md`, `skills/krakozhia/SKILL.md`, and `docs/diagrams/architecture.svg`: update architecture and commands for local Docker Compose, `Makefile`, isolated native workers, and `krakozhia-tui` inside Rex (single-line Markdown bullets/paragraphs, STE, no em-dashes or en-dashes).
- [ ] **Step 3: Run full automated test suites**
  - Run: `go vet ./... && go test -race ./... && cargo fmt --manifest-path tui/Cargo.toml --check && cargo clippy --manifest-path tui/Cargo.toml --all-targets -- -D warnings && cargo test --manifest-path tui/Cargo.toml && python3 -m unittest discover -s kb/hooks -p 'test_*.py' -v`
  - Expected: PASS (exit `0`).
- [ ] **Step 4: Run local cutover (Option 1: fresh local DB, leave remote Kubernetes untouched)**
  - Run: `make deploy`
  - Verify `curl -fsS http://127.0.0.1:8080/healthz` returns `{"database":"ok","status":"ok"}`.
  - Verify `krakozhia skills list --json` lists all 35 enabled skills, `krakozhia review list` exits `0`, `krakozhia-tui --help` exits `0`.
  - Update `/Users/valery/.gemini/config/mcp_config.json` `mcpServers.krakozhia` to `{"serverUrl": "http://127.0.0.1:8080/mcp"}` (no `headers`/Authorization; never print other MCP tokens).
  - Update local CLI `config.json` (if it exists) to `http://127.0.0.1:8080` and `grpc://127.0.0.1:9090` (remove `token`).
  - Smoke-test worker isolation by confirming `PrepareIsolatedReviewerEnv` paths contain only auth symlinks and zero host `AGENTS.md`, `hooks.json`, or `.agents/skills`.
- [ ] **Step 5: Commit**
  - Run: `git add -A && git commit -s -S -m "refactor(desktop,ci,docs): remove GPUI client and switch docs and CI to local Compose and TUI"`
