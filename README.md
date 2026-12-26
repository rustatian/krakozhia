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
| `crates/kb` (`krakozhia-kb`) | Knowledge base HTTP and MCP server (PostgreSQL) |
| `crates/workflow` (`krakozhia-workflow`) | Temporal host for `ReviewWorkflow` and `AuditPassWorkflow` |
| `crates/worker` (`krakozhia-worker`) | Isolated Temporal worker that runs review activities |
| `crates/cli` (`krakozhia`) | CLI for code reviews and review skills uploads |
| `crates/ktui` (`ktui`) | Terminal UI that connects directly to Temporal gRPC |

## Code Reviews

1. Push a repository snapshot from a feature branch with `krakozhia review push`.
2. `ReviewWorkflow` runs `AuditPassWorkflow` on `krakozhia-worker` pods against the full snapshot stored in RustFS.
3. Verify each finding against the source code. Submit triage verdicts with `krakozhia review triage <id> --file triage.json`.
4. Confirm fixes or approve the review in `ktui`. Apply the approved fixes. Push the next revision with `krakozhia review push --review <id> --fixed <ids>`.

## Knowledge Base and Skills

`krakozhia-kb` serves 8 stateless MCP tools at `/mcp` for projects, documents, hybrid search, and benchmarks, plus `/healthz` and `/metrics`. Hybrid search combines `pgvector` embeddings (`gemini-embedding-2`), PostgreSQL full-text search, and `pg_trgm`. When `GEMINI_API_KEY` is unset, search uses lexical matching only.

The `kb/` directory stores Git-tracked rules (`kb/AGENTS.md`, `kb/rules/`), hooks (`kb/hooks/`), and domain skills (`kb/skills/`). Run `make sync-skills` to upload the packaged review skills bundle (`kb/review-skills.json`) to RustFS.

## Usage

Install `krakozhia` and `ktui`:

```sh
make install
```

Run `krakozhia help` or `ktui --help` for all options:

- `krakozhia review push`: upload a snapshot to RustFS, start or update a review, and wait for audit results.
- `krakozhia review triage <id> --file triage.json`: submit triage verdicts and wait for the review decision.
- `krakozhia review watch <id>`: wait for the next phase or status change.
- `krakozhia review list`: list reviews from Temporal.
- `krakozhia skills upload`: validate and upload `skills/bundle.tar.zst` to RustFS.
- `ktui [review_id]`: open the terminal UI.

## Development

- `make test`: run `cargo fmt --check`, `cargo clippy`, `cargo test --workspace`, and `kb/hooks` Python tests.
- `make sync-skills`: upload `skills/bundle.tar.zst` to RustFS.
- `make build-push`: build and push `kb`, `workflow`, and `worker` `linux/amd64` images to Zot.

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
