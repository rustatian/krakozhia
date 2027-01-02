# krakozhia

[![CI](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml/badge.svg)](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml)
![Rust 2024](https://img.shields.io/badge/Rust-2024-000000?logo=rust&logoColor=white)

Self-hosted local Temporal code review system and hybrid knowledge base written in Rust. It runs locally in Docker Compose with isolated reviewer worker containers, a shared LSP and static analysis service, and a terminal review workbench.

## Key Approaches

- **Temporal entity workflow:** `ReviewWorkflow` runs each audit pass in process with live state queries, reliable retries, and best-effort HTTP sync to `krakozhia-kb`. See [Approaches and Architecture](https://github.com/rustatian/krakozhia/wiki/Approaches-and-Architecture).
- **Four-stage adversarial verification:** The pipeline runs Find (general or up to 4 of 5 specialist lenses), Deduplicate, fan-out Adversarial Verify (batches of up to 3 findings in waves of up to 6 workers), and deterministic Rank. See [Approaches and Architecture](https://github.com/rustatian/krakozhia/wiki/Approaches-and-Architecture).
- **Shared semantic analysis:** `krakozhia-lsp` runs 11 compiler and linter checks before review starts, warms 5 LSP servers inside a persistent `lsp-cache` volume, and exposes 9 read-only MCP tools. See [LSP and Static Analysis](https://github.com/rustatian/krakozhia/wiki/LSP-and-Static-Analysis).
- **Delta audits and cumulative memory:** Revision 2+ packs `delta.patch` automatically, falls back to a full audit after rebase, and carries prior decisions across revisions in `PRIOR_DECISIONS.md`. See [Usage Guide](https://github.com/rustatian/krakozhia/wiki/Usage-Guide).
- **Strict worker isolation:** Reviewer workers run as non-root read-only containers with zero database, KB, or GitHub credentials, and snapshots strip untrusted agent harness config JSON files. See [Approaches and Architecture](https://github.com/rustatian/krakozhia/wiki/Approaches-and-Architecture).
- **Centralized skills and hybrid knowledge base:** Workers cache the ETag-versioned `review-skills/` bundle (28 skills and `GLOBAL_RULES.md`), while `krakozhia-kb` serves 11 MCP tools over hybrid `pgvector`, full-text, and `pg_trgm` RRF search. See [Review Skills and Knowledge Base](https://github.com/rustatian/krakozhia/wiki/Review-Skills-and-Knowledge-Base).

## Architecture

![Krakozhia architecture](docs/diagrams/architecture.svg)

| Crate | Purpose |
| :--- | :--- |
| `crates/protocol` | Shared DTOs and Temporal workflow contracts |
| `crates/artifacts` | RustFS S3 client and `tar.zst` archive codecs |
| `crates/kb` (`krakozhia-kb`) | Knowledge base HTTP and MCP server (PostgreSQL 19, 11 tools) |
| `crates/lsp` (`krakozhia-lsp`) | Shared semantic LSP, AST search, and static diagnostics service (11 checks, 9 MCP tools) |
| `crates/workflow` (`krakozhia-workflow`) | Temporal host for `ReviewWorkflow` and trusted KB review sync |
| `crates/worker` (`krakozhia-worker`) | Isolated Temporal worker that runs find, deduplicate, and verify activities |
| `crates/cli` (`krakozhia`) | CLI for code reviews and review skills uploads |
| `crates/ktui` (`ktui`) | Terminal UI that connects directly to Temporal gRPC |

## Documentation

Full guides live in the [GitHub Wiki](https://github.com/rustatian/krakozhia/wiki):

| Page | Topics |
| :--- | :--- |
| [Home](https://github.com/rustatian/krakozhia/wiki/Home) | Overview and documentation map |
| [Installation](https://github.com/rustatian/krakozhia/wiki/Installation) | Prerequisites, clean setup, secret permissions, MCP wiring, and backup restore |
| [Usage Guide](https://github.com/rustatian/krakozhia/wiki/Usage-Guide) | Review loop, CLI commands, `ktui` keybindings, coding-agent flow, and 11 KB MCP tools |
| [Approaches and Architecture](https://github.com/rustatian/krakozhia/wiki/Approaches-and-Architecture) | Design rationale, 4-stage pipeline, delta audits, isolation boundary, and simplicity rules |
| [LSP and Static Analysis](https://github.com/rustatian/krakozhia/wiki/LSP-and-Static-Analysis) | 11 static checks, 5 LSP servers, 9 MCP tools, cache eviction, and tuning env vars |
| [Review Skills and Knowledge Base](https://github.com/rustatian/krakozhia/wiki/Review-Skills-and-Knowledge-Base) | 28 skills, `GLOBAL_RULES.md`, routing rules, hybrid RRF search, and review analytics |
| [Operations and Troubleshooting](https://github.com/rustatian/krakozhia/wiki/Operations-and-Troubleshooting) | Per-crate rebuild matrix, safe upgrades, PostgreSQL 19 tests, and failure fixes |

## Quick Start

Install these host prerequisites first: Docker Engine with Docker Compose v2, the Rust 2024 toolchain, `protobuf-compiler` (`protoc`), and an Antigravity (`agy`) OAuth token file.

1. Copy `.env.example` to `.env` (mode `0600`) and set URL-safe database passwords (`POSTGRES_PASSWORD`, `KRAKOZHIA_DB_PASSWORD`, `TEMPORAL_DB_PASSWORD`). Leave `GEMINI_API_KEY` empty to use lexical search only.
2. Create `.secrets/` (mode `0700`) with `rustfs-access-key`, `rustfs-secret-key`, and `antigravity-oauth-token` (each file mode `0444` so non-root container UIDs `10001` and `65532` can read them).
3. Copy `rustfs-access-key` and `rustfs-secret-key` to `~/.config/krakozhia/s3-access-key` and `~/.config/krakozhia/s3-secret-key` (directory mode `0700`, files mode `0600`).
4. Build and start the Docker Compose stack:

```sh
make build && make up
```

5. Install the `krakozhia` CLI and `ktui` terminal UI:

```sh
make install
```

6. Upload the review skills bundle to RustFS:

```sh
make sync-skills
```

7. Connect `agy` to the local Knowledge Base MCP server:

```sh
agy mcp add krakozhia http://127.0.0.1:8080/mcp
```

For full copy-paste commands, verification checks, and migrating an existing instance with `make restore`, read the [Installation](https://github.com/rustatian/krakozhia/wiki/Installation) wiki page.

## Usage

1. Commit your branch changes and run `krakozhia push [--base REF] [--summary TEXT]`. The CLI auto-detects any open review on the branch, uploads a snapshot to RustFS, prints `review_id=<id> revision=<n>` to stderr, and waits for `fixes_approved`, `approved`, or `failed`.
2. Open `ktui [review_id]` to inspect the 4-stage graph, verified findings, verifier proof notes, and severities. In the Findings tab (`2`), press `d` to dismiss a finding or `S` to send actionable findings to the Fix Queue; return to the Inbox (`Esc`) and press `a` to approve.
3. Apply valid fixes, commit, push the branch, and run `krakozhia push [--summary TEXT]` again for Revision 2+.

CLI commands:

- `krakozhia push [review_id] [--base REF] [--summary TEXT]`: pack and upload a committed snapshot, start or update a review, and wait for a decision.
- `krakozhia watch <id>`: reconnect to an active review and wait for `fixes_approved`, `approved`, or `failed`.
- `krakozhia skills upload [--manifest PATH] [--dry-run]`: validate and upload `skills/bundle.tar.zst` to RustFS.
- `ktui [review_id]`: open the terminal review workbench.

See [Usage Guide](https://github.com/rustatian/krakozhia/wiki/Usage-Guide) for keybindings, environment variables, stacked PRs, and coding-agent workflows.

## Local Endpoints

All published ports bind to `127.0.0.1`:

| Service | URL | Auth |
| :--- | :--- | :--- |
| Knowledge Base MCP | `http://127.0.0.1:8080/mcp` | None |
| LSP Service | `http://127.0.0.1:8090` | None |
| Temporal Frontend gRPC | `http://127.0.0.1:7233` | None |
| Temporal Web UI | `http://127.0.0.1:8233` | None |
| RustFS S3 | `http://127.0.0.1:9000` | SigV4 (`~/.config/krakozhia/s3-*` or `KRAKOZHIA_S3_*`) |
| RustFS Console | `http://127.0.0.1:9001` | RustFS access and secret key |
| PostgreSQL 19 | `127.0.0.1:5432` | `.env` credentials |

## Development

- `make up` / `make down` / `make ps` / `make logs`: manage the local Docker Compose stack.
- `make build` (or `build-kb`, `build-workflow`, `build-worker`, `build-lsp`): rebuild local container images.
- `make temporal ARGS="workflow list"`: run `temporal` CLI commands against the local Compose server.
- `make test`: run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`.
- `make sync-skills`: upload `skills/bundle.tar.zst` to local RustFS.
- `make install`: install `krakozhia` and `ktui` (or use `install-cli` and `install-ktui`).

To include PostgreSQL integration tests, start an ephemeral `pgvector/pgvector:pg19` container on a free localhost port (not `5432`, which Compose Postgres binds):

```sh
env KRAKOZHIA_TEST_DSN=postgres://postgres:postgres@127.0.0.1:15439/krakozhia make test
```

See [Operations and Troubleshooting](https://github.com/rustatian/krakozhia/wiki/Operations-and-Troubleshooting) for the per-crate rebuild matrix and safe workflow upgrade steps.
