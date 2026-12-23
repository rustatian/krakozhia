# Local Docker Compose, Isolated Workers, and Rex TUI Design

Date: 2026-12-23

## Intent and Why

`krakozhia` currently relies on a native macOS GPUI desktop application (`desktop/`), a remote Kubernetes deployment (`deploy/k8s/`), Bearer token authentication, gRPC TLS certificates, dual internal/external gRPC listeners, macOS Keychain storage, and remote GitHub base-overlay fetching. That remote infrastructure adds build weight, deployment steps, and authentication friction for a single-user tool.

This design removes all GPUI code and Kubernetes deployment assets, runs the backend stack locally with Docker Compose, isolates the `agy` and `codex` reviewer workers completely from personal host skills and configs, removes local transport security overhead, and replaces the desktop client with a self-contained Rust `ratatui` TUI designed for Rex 1.0.1.

## Goals, Non-Goals, and Anti-Goals

### Goals

- Remove all GPUI code (`desktop/`) and all Kubernetes, systemd, and remote worker container assets (`deploy/k8s/`, `deploy/systemd/`, `deploy/docker/Dockerfile.worker-agy`, `deploy/docker/Dockerfile.worker-codex`).
- Run stock PostgreSQL 19 (all 11 existing tables unchanged), the Temporal dev server with persistent SQLite storage, and `krakozhia serve` via a root `compose.yaml` bound exclusively to `127.0.0.1`.
- Run `worker-agy` and `worker-codex` natively on macOS (`krakozhia review worker`) with complete subprocess isolation (`HOME`, `CODEX_HOME`, `--settings`, `--ignore-user-config`, `--ignore-rules`, and no default `$HOME` skill discovery) so reviewers see only database-backed skills materialized by `krakozhia`.
- Remove remote authentication and transport security overhead: Bearer token checks on `/mcp` and gRPC, `KRAKOZHIA_API_TOKEN`, gRPC TLS hot-reload, the dual `:9091` internal plaintext listener split, the `krakozhia://` deep-link scheme, and the GHCR/ArgoCD rollout workflow.
- Build a self-contained Rust TUI (`tui/`, binary `krakozhia-tui`) with live gRPC streams, adaptive ~12 FPS running-check animations, full `Graph`, `Findings`, `Changes`, and `Overview & Discussion` views, approval and fix-queue actions, and native Rex `OSC 7501`, `OSC 7577`, and `rex open` support.

### Non-Goals

- Rewriting PostgreSQL storage to SQLite or replacing the `review_skills` and `review_skill_files` tables.
- Rebuilding Mermaid SVG canvases, macOS Keychain storage, macOS AppKit windows, a Settings UI, or a Prompts catalog browsing UI inside the TUI (audit prompt inspection via the `p` modal stays).
- Supporting remote multi-user access, TLS termination, or Kubernetes clusters.
- Adding `workflow.GetVersion`, workflow patching, or mixed-version compatibility branches (per `AGENTS.md`).

### Anti-Goals

- Reviewer `agy` or `codex` subprocesses reading personal `~/.agents/skills/`, `~/.gemini/AGENTS.md`, `~/.gemini/config/hooks.json`, `~/.gemini/config/plugins/`, `~/.gemini/config/skills.json`, `~/.gemini/config/mcp_config.json`, or `~/.codex/config.toml`.
- High idle CPU usage from TUI animation timers when no audit run is active.
- Host port bindings on `0.0.0.0` or required manual tokens/TLS certificates for local startup.

## Constraints

- Host environment: macOS Apple Silicon (`darwin/arm64`), Docker Desktop `aarch64 linux` (Docker `29.10.2`, Compose `v5.8.1`), Go `1.27.5`, Rust `1.100.1` (edition `2024`), Rex `1.0.1`, `agy 1.6.3`, and `codex 0.179.0`.
- PostgreSQL 19 Docker image stores data under `/var/lib/postgresql` (not `/var/lib/postgresql/data`).
- Existing `proto/krakozhia/v1/*.proto` and `proto/krakozhia.binpb` already expose every RPC the TUI needs (`OpsService.GetMeta`, `WorkspaceService.WatchWorkspace`, and 18 `ReviewService` RPCs); keep the existing proto contracts intact to avoid breaking changes.
- Rust implementation must follow `rust-c-rules`, `rust-best-practices`, and `rust-async-patterns`.
- Go implementation must follow `go-rules`, `use-modern-go`, and `temporal-developer`.

## Approaches

### TUI Runtime

- **Chosen: Self-contained Rust `ratatui` TUI (`tui/`).** Uses `ratatui 0.30.2`, `crossterm 0.29.0`, plaintext `tonic 0.14.11`, `prost 0.14.6`, `imara-diff 0.2`, `syntect 5.3.0`, `base64 0.23.1`, `sha2 0.11.3`, and `clap 4.6.10`. Gives a richer terminal UI than Go, reuses proven `tonic`/`prost`/`imara-diff` patterns from `desktop/`, and drops all GPUI, Metal, and AppKit dependencies.
- **Rejected: Go Bubble Tea inside `krakozhia`.** Single binary, but weaker terminal diff, layout, and graph widget ergonomics than Rust `ratatui`; the user explicitly requested Rust for the TUI.
- **Rejected: Split-pane TUI or minimal Graph-only TUI.** Splits context across panes or forces switching to Git/CLI tools; the user selected the self-contained Option 1 scope.

### Runtime Topology

- **Chosen: Hybrid Docker Compose backend + isolated native macOS workers.** `compose.yaml` runs `postgres:19`, `temporalio/temporal`, and `krakozhia serve` (native `linux/arm64`), while `krakozhia review worker --reviewers agy,codex` runs natively on macOS. Uses existing macOS `agy` and `codex` binaries and logins without Linux `arm64` CLI packaging or Keychain forwarding, and gives workers direct read-only local repository access.
- **Rejected: All-in-Docker Compose including worker containers.** Requires custom Linux `arm64` packaging for `agy` and `codex` and risks OAuth/Keychain failures inside Linux containers.
- **Rejected: Infra-only Compose with native macOS `krakozhia serve`.** Adds a second host process to manage instead of letting Compose supervise the server alongside PostgreSQL and Temporal.

### Storage and Skill Delivery

- **Chosen: Keep PostgreSQL 19 as-is (all 11 tables) + complete worker subprocess isolation.** Reuses `kb/sync-review-skills.sh` and the existing `pgx/v5` store with zero schema rewrite, while isolating `worker-agy` and `worker-codex` at the OS environment and CLI flag boundary.
- **Rejected: Replace DB skill tables with a mounted local YAML manifest.** Requires refactoring `review_skills`, `workerskills`, and proto RPCs and mounting host skill directories into `krakozhia serve`.
- **Rejected: Rewrite PostgreSQL storage to SQLite.** Rewrites roughly 4,000 lines of tested PostgreSQL-specific SQL (`TEXT[]`, `JSONB`, `pg_advisory_xact_lock`, `COLLATE "C"`) while Docker Compose still runs Temporal.

## Detailed Design

### A. Local Docker Compose (`compose.yaml`, `Dockerfile`, Worker Helper)

- Create a root `compose.yaml` with three services:
  - `postgres`: image `postgres:19`, named volume `pgdata:/var/lib/postgresql`, published port `127.0.0.1:5432:5432`, healthcheck `pg_isready -U krakozhia -d krakozhia`, local dev credentials (`krakozhia`/`krakozhia`/`krakozhia`).
  - `temporal`: image `temporalio/temporal`, command `server start-dev --ip 0.0.0.0 --db-filename /data/temporal.db`, named volume `temporaldata:/data`, published ports `127.0.0.1:7233:7233` (gRPC) and `127.0.0.1:8233:8233` (Web UI), healthcheck `temporal operator cluster health`.
  - `krakozhia`: built from root `Dockerfile`, depends on `postgres` and `temporal` (`condition: service_healthy`), env `KRAKOZHIA_DB_DSN=postgres://krakozhia:krakozhia@postgres:5432/krakozhia?sslmode=disable`, `KRAKOZHIA_LISTEN=:8080`, `KRAKOZHIA_GRPC_LISTEN=:9090`, `KRAKOZHIA_PUBLIC_URL=http://127.0.0.1:8080`, `KRAKOZHIA_TEMPORAL_ADDRESS=temporal:7233`, `KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER=true`, `KRAKOZHIA_TEMPORAL_UI_URL=http://127.0.0.1:8233`, published ports `127.0.0.1:8080:8080` and `127.0.0.1:9090:9090`, healthcheck running `["CMD", "/krakozhia", "healthcheck"]` (Our call: add a minimal `krakozhia healthcheck` CLI subcommand that queries `http://127.0.0.1:8080/healthz` so the runtime image stays `gcr.io/distroless/static-debian12:nonroot` with no shell or `curl`).
- Update root `Dockerfile` to accept `ARG TARGETARCH` and compile with `GOOS=linux GOARCH=${TARGETARCH}` (defaulting cleanly under BuildKit for `linux/arm64` on Apple Silicon and `linux/amd64` on CI). Expose only ports `8080` and `9090`.
- Add a small POSIX shell helper `scripts/start-workers.sh` that runs `krakozhia review worker --workflow-worker=false --reviewers agy,codex` with `--work-root "${KRAKOZHIA_WORK_ROOT:-${XDG_STATE_HOME:-$HOME/.local/state}/krakozhia/worker}"`, expands optional colon-separated `KRAKOZHIA_REPO_ROOTS` into repeated `--repo-root` flags, and forwards extra CLI args `"$@"` (Our call: parameterize paths so personal directories never enter Git, and persist `--work-root` under XDG state so isolated `sessions/` survive reboots).
- Add a simple POSIX root `Makefile` helper (no bashisms) with targets `deploy`, `up`, `redeploy`, `sync-skills`, `workers`, `tui`, `down`, `logs`, and `test` so one command starts or rebuilds the stack, waits for `/healthz`, re-syncs review skills with `sh kb/sync-review-skills.sh`, and reinstalls `krakozhia` and `krakozhia-tui`.
- Update `.dockerignore` to ignore `tui/` instead of `desktop/`.
- Seed and update database-backed review skills with `sh kb/sync-review-skills.sh` after `docker compose up -d --build`.

### B. Complete Isolation of `worker-agy` and `worker-codex`

- Remove automatic `$HOME` skill root scanning (`~/.agents/skills`, `~/.gemini/config/skills`, `~/.codex/skills`) from `workerskills.DefaultHostSkillRoots`. Only explicit `--skills-dir` paths are scanned, and the default is empty so workers materialize strictly database-backed skills plus the bundled `krakozhia` skill.
- Isolate `worker-agy` subprocesses in `internal/reviewworker`:
  - Prepare an isolated directory `<workRoot>/_isolated_home/agy/` with empty `.gemini/config/`, no `AGENTS.md`, no `rules/`, no `plugins/`, no `hooks.json`, no `skills.json`, no `mcp_config.json`, and no `.agents/skills/`.
  - If the host user has `~/.gemini/antigravity-cli/antigravity-oauth-token`, symlink only that single file into `<isolated>/.gemini/antigravity-cli/antigravity-oauth-token` (macOS Keychain credentials for `svce="gemini"` remain accessible on macOS).
  - Set `HOME=<isolated>` and `XDG_CONFIG_HOME=<isolated>/.config` in the allowlisted child environment (`internal/workerenv`). Live verification against `agy 1.6.3` confirmed that isolated `HOME` with only `antigravity-oauth-token` symlinked authenticates cleanly (`agy --no-server models` and `usage` exit `0`) and prevents loading host `AGENTS.md`, `rules/`, `plugins/`, `hooks.json`, `skills.json`, `mcp_config.json`, and `.agents/skills/`.
  - Do not pass `--settings '{"disableAllHooks":true,"pluginsDisabled":true}'` to `agy` (live verification against `agy 1.6.3` confirmed both keys fail validation with `unknown setting`). Keep existing `--no-server`, `--mode`, `--model`, `--add-dir`, `--json-schema`, and `-r` flags.
- Isolate `worker-codex` subprocesses in `internal/reviewworker`:
  - Prepare `<workRoot>/_isolated_home/codex/` with `<isolated>/.codex/` as `CODEX_HOME`, no `AGENTS.md`, no `config.toml`, no `hooks.json`, no `plugins/`, and no `skills/`.
  - Symlink only `~/.codex/auth.json` (and `~/.codex/auth.json.lock` if present) into `<isolated>/.codex/`, keep a worker-private `sessions/` directory, and write `krakozhia-<effort>.config.toml` profiles inside the isolated `CODEX_HOME` instead of the user's `~/.codex/`. Live verification against `codex-cli 0.179.0` confirmed `codex login status` exits `0` under isolated `HOME` and `CODEX_HOME`.
  - Our call (atomic token rotation guard): before each `agy` or `codex` turn, restore the auth symlink if missing; after each turn, check `os.Lstat` on the isolated auth path, and if a CLI replaced the symlink with a regular file via atomic rename, atomically copy the refreshed file back to the host auth path (mode `0600`) and restore the symlink (keeping `codex` concurrency at `1`).
  - Set `HOME=<isolated>` and `CODEX_HOME=<isolated>/.codex` in the child environment.
  - Pass `--ignore-user-config --ignore-rules` to both `codex exec` and `codex exec resume` (live verification against `codex-cli 0.179.0` confirmed both subcommands accept those flags).
- Replace remote GitHub base-overlay fetching (`internal/reviewworker/repo_overlay.go` and `KRAKOZHIA_WORKER_GITHUB_TOKEN*`) with local read-only checkout resolution: keep repeatable `--repo-map project=/abs/path` and add repeatable `--repo-root /abs/dir`, which automatically resolves `<dir>/<project>` when that directory exists and falls back to the materialized snapshot when absent.

### C. Local No-Security Simplification (Go Backend and CLI)

- Remove Bearer token enforcement in `internal/server/server.go` (`/mcp`) and `internal/grpcserver/server.go` (`krakozhia.v1.*`). Remove `requireAuth`, `unaryAuthInterceptor`, `streamAuthInterceptor`, and `authorizeMethod`.
- Remove gRPC TLS hot-reload support: delete `internal/grpcserver/tls.go`, remove `KRAKOZHIA_GRPC_TLS_CERT` and `KRAKOZHIA_GRPC_TLS_KEY` handling from `main.go` and `internal/cli/root.go`.
- Remove the internal plaintext listener split: remove `KRAKOZHIA_GRPC_INTERNAL_LISTEN` and `grpcListenerPair` from `main.go`, `internal/cli/root.go`, and tests; run one plaintext gRPC listener.
- Remove the `KRAKOZHIA_API_TOKEN` requirement from `main.go`, `internal/cli/clibase/config.go`, `internal/cli/root.go`, `internal/apiclient/client.go`, and `internal/workerenv/env.go`. Keep decoding legacy `token` keys in `config.json` without error so existing config files remain readable.
- Default standalone `krakozhia serve` listeners to `127.0.0.1:8080` (`KRAKOZHIA_LISTEN`) and `127.0.0.1:9090` (`KRAKOZHIA_GRPC_LISTEN`). Compose explicitly sets `:8080` and `:9090` inside the container network while publishing only `127.0.0.1:8080:8080` and `127.0.0.1:9090:9090` on the host.
- Change CLI defaults in `internal/cli/clibase/config.go` to `url = "http://127.0.0.1:8080"` and `grpc_url = "grpc://127.0.0.1:9090"` so CLI commands work with zero config file and zero environment variables.
- Replace `DefaultPublicURL = "krakozhia://"` in `internal/httpx/httpx.go` with `"http://127.0.0.1:8080"` (and update URL validation in `main.go` and `internal/apiclient/client.go`). Our call: add a minimal `GET /reviews/{id}` handler in `internal/server/server.go` returning HTTP 200 plain text with `Open this review in Rex: krakozhia-tui <id>` so generated review links never return 404.
- **Our call (explicitly noted for review):** Keep `internal/secrets` scanning before storing diffs, design docs, notes, and messages so local private keys or tokens are not accidentally persisted into snapshots that cloud LLM CLIs (`agy` and `codex`) read. Remove it only if the user explicitly asks to drop it too.

### D. Rust TUI (`tui/`, Binary `krakozhia-tui`)

- Standalone Cargo crate at `tui/` (Rust edition `2024`, binary `krakozhia-tui`, no root workspace needed).
- Dependencies: `ratatui 0.30.2`, `crossterm 0.29.0`, `tokio 1`, `tonic 0.14.11` (plaintext, `gzip`), `tonic-prost 0.14.11`, `prost 0.14.6`, `prost-types 0.14.6`, `tonic-prost-build 0.14.11` (compiles `../proto/krakozhia.binpb`), `imara-diff 0.2`, `syntect 5.3.0`, `base64 0.23.1`, `sha2 0.11.3`, `clap 4.6.10`, `serde 1`, `serde_json 1`, `thiserror 2`, `anyhow 1`, `tracing 0.1`, `tracing-subscriber 0.3`.
- CLI interface: `krakozhia-tui [--grpc-url URL] [review-id]`. Endpoint resolution order: `--grpc-url`, `KRAKOZHIA_GRPC_URL`, `config.json` (`KRAKOZHIA_CONFIG`, then `~/Library/Application Support/krakozhia/config.json`, then `~/.config/krakozhia/config.json`), default `http://127.0.0.1:9090`.
- Live streaming: `WorkspaceService.WatchWorkspace` drives the Inbox and header health/agent counters (`reviews_limit: 50`, `activity_limit: 30`), and `ReviewService.WatchReviewEvents` (`STREAM_ROLE_VIEWER`) drives the active Review Detail view. Both reconnect with exponential backoff (`500ms` to `10s`).
- Adaptive animation loop: runs an `85ms` (~12 FPS) tick while any audit node is `Running` or `Queued` (or `reviewing`/`queued`/`rebuttal_running` audit is active); drops to idle/event-driven (or 1s elapsed update only when needed) when no check is running so idle CPU stays near zero.
- **Views:**
  - `Inbox`: status filter tabs (`Active`, `Open`, `Changes`, `Approved`, `Archived`, `Draft`, `All`) (Our call: keep all 7 tabs to match the former GPUI inbox), `/` project/title filter, Braille spinner on rows with active audits, open comment count and confirmed finding count badges, `+add/-del`, inline Approve (same eligibility checks as former `can_approve_summary`), Archive/Reopen, Start Audit, and `Enter` to open Review Detail. Uses `WatchWorkspace` live projection when uncapped and status is not `All`/`Archived`, otherwise calls `ListReviews`.
  - `1:Graph` (auto-selected when the active revision has an active audit): Unicode DAG layout ordering nodes by `node_kind` (`gate` -> `planner` / `codex:full` -> `specialists` -> `synthesizer`), solid active edges and dashed skipped edges. Each node card shows role marker, label, model/effort badge (`deterministic` for `gate`), status, animated Braille spinner + pulsing border + flowing edge pulse marker (`▸`) + live elapsed time + `stage_message` when running, skill count, and raw finding count. Selected-node footer shows assigned skills, target bundles, and full `stage_message`/`skip_reason`/`error_message`. `Enter` jumps to `Findings` filtered by that node; `r` retries a failed retryable node (`RetryReviewAuditRun`); `p` opens the audit prompts modal (`GetReviewAuditPrompts`).
  - `2:Findings`: shows `triage_summary_md`, node filter pills (`All` plus producing nodes counting actionable findings), collapsible hidden section for dismissed/duplicate findings, list + scrollable detail pane (`body_md`, `trigger_md`, `suggested_fix_md`, `main_agent_note`, code refs, discussion messages). Actions: `f` queue fix (`Approved`), `s` skip (`Rejected`), `0` reset (`Pending`), `S` stage all confirmed (`StageConfirmedFindings`), `F` submit fix plan (`SubmitReviewFixPlan`, choose queued vs no fixes needed), `m` ask reviewer composer (`AskReviewFinding`), `g` jump to file and line in `Changes`.
  - `3:Changes`: collapsible compacted file tree (`All`/`Findings` toggle, `/` filter), `imara-diff` snapshot diff with unified patch fallback, `syntect` syntax highlighting with inline word-diff emphasis, hunk (3 context lines) vs full toggle, `n`/`N` hunk navigation, revision picker and compare-revision picker (`CompareReviewFile`), finding range highlighting, inline comment thread cards, `v` toggle viewed (`SetReviewFileViewed`), and `i` inline comment composer (`CreateReviewComment`).
  - `4:Overview & Discussion`: `step_summary_md`, `summary_md`, `d` design-doc modal (`design_doc_md`), tests table, `reading_order` jump list, threaded comments with `n` new general comment, `r` reply, and `e` resolve/reopen (`UpdateReviewCommentStatus`).
- **Global Detail header controls:** `a` approve (enforcing the exact `approve_disabled_reason` precedence: latest revision, ready status, not archived, zero open comments, no blocking audit), `R` reopen, `A` archive, `D` delete (with confirm prompt), `u` start full or delta audit (`StartReviewAudit`), `x` cancel audit (`CancelReviewAudit`), `o` open Temporal UI via `rex open`, `p` audit prompts modal, and unsaved draft guard before leaving Review Detail.
- **Native Rex 1.0.1 Integration:**
  - `OSC 7501` emitter (state transitions only, base64 UTF-8 `title`/`msg` stripped of control characters, whole sequence <= 4096 bytes): emits `working` with `progress=0..100` (`completed*100/total`) while an audit runs, `blocked` with `kind=permission` when `awaiting_human` or ready for approval, `error` when any audit node fails, `done`/`idle` otherwise, and `clear` on exit.
  - `OSC 7577` emitter: reads `OSC7577_TOKEN` at startup and immediately removes it from the process environment before spawning any child process; emits SHA-256 signed `argv=["krakozhia-tui", "<review-id>"]` (or `["krakozhia-tui"]` on Inbox) and `cwd` on route changes; emits `clear=1` only on clean `q` exit, not on `SIGTERM` or `SIGHUP`.
  - External URL opening: calls `rex open <url>` when `REX_BLOCK` is set, falling back to `open <url>` on macOS outside Rex.

### E. Removals, CI, Rules, Docs, and Local Cutover

- Delete `desktop/`, `deploy/k8s/`, `deploy/systemd/`, `deploy/docker/Dockerfile.worker-agy`, and `deploy/docker/Dockerfile.worker-codex`.
- Update `.github/workflows/ci.yaml`: remove the `image` job (GHCR publishing), keep `lint`, `proto`, `test`, and `test-windows`, and add a `tui` job running `cargo fmt --manifest-path tui/Cargo.toml --check`, `cargo clippy --manifest-path tui/Cargo.toml --all-targets -- -D warnings`, and `cargo test --manifest-path tui/Cargo.toml`.
- Update `~/.gemini/config/rules/workstation.md` to remove the `krakozhia` GHCR/ArgoCD rollout rule.
- Update `README.md`, `docs/diagrams/architecture.svg`, and `skills/krakozhia/SKILL.md` to document local Docker Compose, isolated native workers, and `krakozhia-tui` inside Rex.
- Local cutover sequence during execution (Option 1 approved): start fresh with an empty local `pgdata` volume, run `make deploy` (which starts `docker compose up -d --build`, waits for `/healthz`, runs `sh kb/sync-review-skills.sh` to seed the 35 curated review skills, and installs `krakozhia` and `krakozhia-tui`), update `~/.gemini/config/mcp_config.json` `krakozhia` URL to `http://127.0.0.1:8080/mcp` (removing any Authorization header), and update local CLI config (if present) to `http://127.0.0.1:8080` and `grpc://127.0.0.1:9090`. Leave the remote Kubernetes deployment and `rustatian/infrastructure` untouched until you verify the local workflow and decommission them separately.

## Left to the Builder

- Exact `ratatui` color palette tokens and Unicode box-drawing styling.
- Internal module layout, private structs, and state enum organization inside `tui/src/`.
- Secondary modal navigation keys (confirm dialogs, scroll speed, help overlay layout).
- `syntect` fallback behavior when a file extension has no matching syntax definition.
- Specific test fixtures and table-driven edge-case lists for Go and Rust tests.
