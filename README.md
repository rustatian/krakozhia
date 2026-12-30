# krakozhia

[![CI](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml/badge.svg)](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml)
![Rust 2024](https://img.shields.io/badge/Rust-2024-000000?logo=rust&logoColor=white)

Self-hosted Temporal code review system and hybrid knowledge base written in Rust.

## Architecture

![Krakozhia architecture](docs/diagrams/architecture.svg)

| Crate | Purpose |
| :--- | :--- |
| `crates/protocol` | Shared DTOs and Temporal workflow contracts |
| `crates/artifacts` | RustFS S3 client and `tar.zst` archive codecs |
| `crates/kb` (`krakozhia-kb`) | Knowledge base HTTP and MCP server (PostgreSQL, 11 tools) |
| `crates/lsp` (`krakozhia-lsp`) | Shared semantic LSP, AST search, and static diagnostics service (9 MCP tools) |
| `crates/workflow` (`krakozhia-workflow`) | Temporal host for `ReviewWorkflow` and trusted KB review sync |
| `crates/worker` (`krakozhia-worker`) | Isolated Temporal worker that runs find, deduplicate, and verify activities |
| `crates/cli` (`krakozhia`) | CLI for code reviews and review skills uploads |
| `crates/ktui` (`ktui`) | Terminal UI that connects directly to Temporal gRPC |

## Code Reviews

1. Push a committed branch snapshot with `krakozhia push [--base REF] [--summary TEXT]`. The CLI derives project identity from Git, auto-detects any open review on the branch, prints `review_id=<id> revision=<n>` to stderr, and waits continuously until `fixes_approved`, `approved`, or `failed`.
2. `ReviewWorkflow` executes an in-process audit pass: Stage 0b calls `krakozhia-lsp` (`POST /internal/workspaces/prepare`) to sync the snapshot, run compilers and static linters, and warm LSP servers when `KRAKOZHIA_LSP_URL` is configured, then schedules isolated `krakozhia-worker` pods for Find (general or up to 4 of 5 specialist lenses), Deduplicate, fan-out Adversarial Verify (batches of at most 3 findings in parallel waves of at most 6 pods), and deterministic Rank. Workers stage `STATIC_DIAGNOSTICS.md` for planner, general, specialist, and verifier steps, and write `.agents/mcp_config.json` for general, specialist, and verifier steps when LSP is ready.
3. Verified findings transition straight to `awaiting_human` in `ktui` with verifier proof notes and calibrated severities. Dismiss false positives or low-priority items with `d`, send approved findings to the Fix Queue with `S`, or approve with `a` (from either `awaiting_human` or `fixes_approved`). When the review closes on approval, `ReviewWorkflow` runs best-effort `DELETE /internal/workspaces/{review_id}` cleanup on `krakozhia-lsp`.
4. Apply valid fixes, commit, push the branch, and run `krakozhia push [--summary TEXT]` again. Revision 2+ packs `delta.patch` automatically (falling back to a full audit after rebase), marks prior approved findings as fixed automatically, and carries cumulative prior decisions across revisions. If an approved finding is a false positive, discuss it in chat and approve directly from `fixes_approved` when no changes are needed.
5. `krakozhia-workflow` syncs complete structured review history to `krakozhia-kb` over internal HTTP (`POST /internal/reviews/sync`) while keeping reviewer worker pods isolated from the database.

## Knowledge Base and Skills

`krakozhia-kb` serves 11 stateless MCP tools at `/mcp` for projects, documents, hybrid search, benchmarks, and review history (`kb_get_review`, `kb_search_reviews`, `kb_review_stats`), plus `/internal/reviews/sync`, `/healthz`, and `/metrics`. Hybrid search combines `pgvector` embeddings (`gemini-embedding-2`), PostgreSQL full-text search, and `pg_trgm`. When `GEMINI_API_KEY` is unset, search uses lexical matching only.

The `review-skills/` directory stores the self-contained remote review skills bundle (`review-skills/manifest.json`, `review-skills/GLOBAL_RULES.md`, and static review skills). Run `make sync-skills` to upload `skills/bundle.tar.zst` to RustFS. Workers extract `GLOBAL_RULES.md` to `$HOME/.gemini/AGENTS.md` on refresh so `agy` loads it as global rules. Personal workstation `AGENTS.md`, rules, hooks, and host skills live in `rustatian/dotfiles` under `ai/`.

## Usage

Install `krakozhia` and `ktui`:

```sh
make install
```

Run `krakozhia help` or `ktui --help` for all options:

- `krakozhia push [review_id] [--base REF] [--summary TEXT]`: upload a committed snapshot (with `delta.patch` on revision 2+) to RustFS, start or update a review, print `review_id=<id> revision=<n>` to stderr, and wait until `fixes_approved`, `approved`, or `failed`.
- `krakozhia watch <id>`: reconnect to an existing review and wait until `fixes_approved`, `approved`, or `failed`.
- `krakozhia skills upload [--manifest PATH] [--dry-run]`: validate and upload `skills/bundle.tar.zst` to RustFS.
- `ktui [review_id]`: open the terminal UI.

## Development

- `make test`: run `cargo fmt --check`, `cargo clippy`, and `cargo test --workspace`.
- `make sync-skills`: upload `skills/bundle.tar.zst` to RustFS.
- `make build-push`: build and push `kb`, `workflow`, `worker`, and `lsp` `linux/amd64` images to Zot (`TAG` defaults to the exact Git tag on `HEAD`; per-image targets are `build-push-kb`, `build-push-workflow`, `build-push-worker`, and `build-push-lsp`).
- `make install`: install `krakozhia` and `ktui` locally (per-binary targets are `install-cli` and `install-ktui`).

To include PostgreSQL integration tests, set `KRAKOZHIA_TEST_DSN` to a `pgvector/pgvector:pg19` instance:

```sh
env KRAKOZHIA_TEST_DSN=postgres://postgres:postgres@127.0.0.1:15439/krakozhia make test
```

## Endpoints and MCP

| Service | URL | Auth |
| :--- | :--- | :--- |
| Knowledge Base MCP | `https://kb.lab.rustatian.me/mcp` | None |
| Temporal Frontend gRPC | `https://temporal-grpc.lab.rustatian.me` | None |
| RustFS S3 | `https://s3.lab.rustatian.me` | SigV4 (`KRAKOZHIA_S3_ACCESS_KEY`, `KRAKOZHIA_S3_SECRET_KEY`) |

Connect MCP clients to `https://kb.lab.rustatian.me/mcp` (Streamable HTTP):

```sh
claude mcp add --transport http --scope user krakozhia https://kb.lab.rustatian.me/mcp
```
