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
| `crates/workflow` (`krakozhia-workflow`) | Temporal host for `ReviewWorkflow` and trusted KB review sync |
| `crates/worker` (`krakozhia-worker`) | Isolated Temporal worker that runs find, deduplicate, and verify activities |
| `crates/cli` (`krakozhia`) | CLI for code reviews, disputes, and review skills uploads |
| `crates/ktui` (`ktui`) | Terminal UI that connects directly to Temporal gRPC |

## Code Reviews

1. Push a repository snapshot from a feature branch with `krakozhia review push [--depth quick|standard|deep]`.
2. `ReviewWorkflow` executes an in-process 4-stage audit pass across isolated `krakozhia-worker` pods: Find (general or up to 5 specialist lenses), Deduplicate, fan-out Adversarial Verify (batches of at most 3 findings in parallel waves of at most 6 pods), and deterministic Rank.
3. Verified findings transition straight to `awaiting_human` in `ktui` with verifier proof notes and calibrated severities. Dismiss false positives or low-priority items with `d`, send approved findings to the Fix Queue with `S`, or approve with `a`.
4. If an approved finding is a false positive, submit source or test proof with `krakozhia review dispute <id> --finding <fid> --note "<proof>"` to return the review to `awaiting_human`.
5. Apply approved fixes and push Revision N+1 with `krakozhia review push --review <id> --fixed <ids>`. Revision 2+ packs `delta.patch` automatically (use `--full` to force a full-branch re-audit) and carries cumulative prior decisions across revisions.
6. `krakozhia-workflow` syncs complete structured review history to `krakozhia-kb` over internal HTTP (`POST /internal/reviews/sync`) while keeping reviewer worker pods isolated from the database.

## Knowledge Base and Skills

`krakozhia-kb` serves 11 stateless MCP tools at `/mcp` for projects, documents, hybrid search, benchmarks, and review history (`kb_get_review`, `kb_search_reviews`, `kb_review_stats`), plus `/internal/reviews/sync`, `/healthz`, and `/metrics`. Hybrid search combines `pgvector` embeddings (`gemini-embedding-2`), PostgreSQL full-text search, and `pg_trgm`. When `GEMINI_API_KEY` is unset, search uses lexical matching only.

The `kb/` directory stores Git-tracked rules (`kb/AGENTS.md`, `kb/rules/`), hooks (`kb/hooks/`), and domain skills (`kb/skills/`). Run `make sync-skills` to upload the packaged review skills bundle (`kb/review-skills.json`) to RustFS.

## Usage

Install `krakozhia` and `ktui`:

```sh
make install
```

Run `krakozhia help` or `ktui --help` for all options:

- `krakozhia review push`: upload a snapshot (with `delta.patch` on revision 2+) to RustFS, start or update a review, and wait for verified results.
- `krakozhia review dispute <id> --finding <fid> --note "<proof>"`: dispute one or more approved findings with proof and wait for the human decision.
- `krakozhia review watch <id>`: wait for the next actionable phase or status change.
- `krakozhia review list`: list reviews from Temporal.
- `krakozhia skills upload`: validate and upload `skills/bundle.tar.zst` to RustFS.
- `ktui [review_id]`: open the terminal UI.

## Development

- `make test`: run `cargo fmt --check`, `cargo clippy`, `cargo test --workspace`, and `kb/hooks` Python tests.
- `make sync-skills`: upload `skills/bundle.tar.zst` to RustFS.
- `make build-push`: build and push `kb`, `workflow`, and `worker` `linux/amd64` images to Zot (`TAG` defaults to the exact Git tag on `HEAD`; per-image targets are `build-push-kb`, `build-push-workflow`, and `build-push-worker`).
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
