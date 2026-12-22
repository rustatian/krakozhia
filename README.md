# krakozhia

[![CI](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml/badge.svg)](https://github.com/rustatian/krakozhia/actions/workflows/ci.yaml)
![Go 1.27](https://img.shields.io/badge/Go-1.27-00ADD8?logo=go&logoColor=white)

Self-hosted knowledge base for coding agents, backed by PostgreSQL 19 (`pgvector`, weighted `tsvector`, `pg_trgm`) and Google Cloud Vertex AI inference (`gemini-embedding-2`, `gemini-helium`, and Discovery Engine `semantic-ranker-default-004`).

`krakozhia` stores versioned Markdown specs and decisions, memory notes, live and synced GitHub repositories, issues, pull requests, discussions, comments, and check runs, benchmarks, language-scoped engineering learnings, curated topic reading resources, and interactive pre-push code reviews.

## Architecture

![Krakozhia system architecture](docs/diagrams/architecture.svg)

## How Multi-Hop Graph Traversal Works

Knowledge records connect through typed edges in `record_links` (`supersedes`, `possible_supersedes`, `related_to`, `implements`, `evidenced_by`, `derived_from` across `doc`, `note`, `github`, `learning`, and `resource`) plus structural foreign-key links (`benchmarks.document_id` and `github_items.parent_number`). Multi-hop traversal runs inside PostgreSQL using cycle-guarded `WITH RECURSIVE` queries that track visited `"kind:id"` keys in an array so cyclic graphs always terminate cleanly:

- **Transitive Supersede Chains (up to 6 hops)**: `ListSupersededDocsDetailed` follows `supersedes` and `possible_supersedes` chains from older documents to the newest terminal active document (`spec-v1 -> spec-v2 -> spec-v3` marks `spec-v1` as superseded by `spec-v3`). Confirmed `supersedes` chains take precedence over speculative `possible_supersedes` chains. Confirmed links apply a `0.65x` penalty, and speculative links apply a `0.85x` penalty.
- **Bidirectional `find_related` (1 to 4 hops)**: `KnowledgeService.FindRelated`, MCP `find_related`, and `krakozhia related <id>` call `FindRelated`. `FindRelated` follows incoming and outgoing `record_links` edges and keeps the shortest hop with `DISTINCT ON`. It merges structural benchmark and GitHub parent or sub-issue links. For multi-chunk documents, it selects up to 4 diverse representative chunk vectors with farthest-point sampling (MaxSim) and returns top-k `pgvector` HNSW semantic nearest neighbors across documents, notes, GitHub items, active learnings, and resources.
- **Graph-Boosted Search and Terminal Superseder Injection**: `SearchKnowledge` injects missing terminal superseding documents (resolved across up to 6 hops) into the candidate pool before reranking. It uses the top 5 hybrid RRF hits as seeds and batch-loads 1-hop edges through composite `(source_kind, source_id)` and `(target_kind, target_id)` indexes with `UNNEST`. Non-superseded candidates linked to a seed receive a `1.08x` boost that survives cross-encoder reranking. Each returned `SearchHit` attaches up to 5 compact `related` pointers.
- **Nearest-Neighbor Peer Linking**: During `enrich_doc`, `FindSimilarProjectDocuments` selects up to 12 semantically close peer documents in the same project. It computes MaxSim chunk proximity over representative chunk vectors with HNSW indexes and backfills remaining slots with recent documents when vectors are absent. Vertex AI `gemini-helium` emits `possible_supersedes` and up to 5 `related_to` links marked `source = 'auto'`. Re-enrichment replaces stale `auto` links for a revision and preserves `manual` links.

![Typed knowledge graph and multi-hop traversal](docs/diagrams/multihop-graph.svg)

## Retrieval, Graph, and Consistency Upgrades

The retrieval and storage pipeline implements five coordinated improvements:

1. **Fence-Aware Chunking, Parallel HNSW and Lexical Retrieval, and Log-Odds Reranking**: Markdown splitting (`internal/chunk`) divides documents at H1 to H4 headings into 2,000-rune chunks with 200-rune word-boundary overlap. It keeps fenced code blocks intact and splits oversized fences on line boundaries with balanced fence markers. Hybrid search runs per-kind `pgvector` HNSW scans (`hnsw.iterative_scan = relaxed_order`, 0.68 cosine distance cap in hybrid mode, and 3 chunks per document per pool) in parallel with coverage-weighted `tsvector` (`setweight` tiers A/B/C, distinct-term coordination, conjunctive `AND` bonus, and phrase bonus). Selective `pg_trgm` fallback runs only when full-text search returns fewer hits than the limit or when the query contains a short identifier. Document saves and enrichment backfills batch 1024-dim MRL embeddings via Vertex AI `gemini-embedding-2` (`:batchEmbedContents`) with automatic single-item fallback. Cross-encoder reranking overfetches `max(limit*3, 25)` candidates and sends structured title and content (capped at 2,000 runes) to Vertex AI Discovery Engine (`semantic-ranker-default-004`). It converts calibrated ranking scores to clamped log-odds logits and combines them with recency, supersede, closed, and `1.08x` graph priors in log-odds space (`sigmoid(logit + ln(prior))`). Document deduplication (`DedupeDocs`) runs after reranking so the cross-encoder selects the best section of multi-chunk documents. Reranking stores `rerank_score` on hits and is enabled by default on MCP `search_knowledge`.
2. **Typed Multi-Hop Graph and MaxSim Semantic Neighbor Discovery**: `record_links` adds composite source and relation-target indexes with `ValidateRecordLink` and `source` provenance (`manual` or `auto`). The graph supports confirmed-first 6-hop supersede resolution (`0.65x` confirmed and `0.85x` speculative), terminal superseder injection, and `1.08x` 1-hop graph-boosted search with attached `RelatedRef` pointers. Multi-hop `find_related` uses MaxSim representative-chunk nearest neighbors across documents, notes, GitHub items, active learnings, and resources. In `enrich_doc`, HNSW nearest-neighbor peer selection supplies candidate documents for `possible_supersedes` and `related_to` edges.
3. **Optimistic Revision Concurrency Control and Historical Section Reads**: `SaveDocument` supports an optional `expected_revision` precondition (`0` requires a new document; `N` requires `current_revision == N`) guarded by `FOR UPDATE` row locking and unique-constraint handling. Mismatches return `ErrConflict` across Store, gRPC, MCP `save_document`, and CLI `krakozhia save --expected-revision N`. Requesting `<doc_id>#<index>` with an explicit historical `revision` splits that stored revision on demand instead of returning the latest text. Repeat saves with unchanged content and complete vectors skip redundant embedding calls.
4. **Transcript Budgeting and Revision-Safe Enrichment**: Chat transcript extraction (`internal/chats`) budgets excerpts on turn boundaries and compacts middle assistant replies first so middle user turns stay intact for learning extraction. Derived enrichment writes check `current_revision` on documents and `content_hash` on notes to block outdated updates from concurrent jobs. Enrichment updates keep source `updated_at` timestamps unchanged for recency scoring and delete outdated `auto` links while keeping `manual` links. Note embeddings strip YAML frontmatter and include structured metadata, while `enrich_doc` recovers missing chunk vectors left unembedded by write-time outages. `ClaimNextJob` runs `enrich_doc` and `enrich_note` ahead of bulk background jobs (`extract_learnings`, `embed_github_item`).
5. **Learning Verification, Write-Time Deduplication, and Curation**: `FormatUserFocusedExcerpt` trims chat transcripts on turn boundaries so late-session user corrections stay complete. Learning writes enforce the five canonical categories (`style`, `discussion`, `workflow`, `engineering`, `communication`). MCP `save_learning` and background `extract_learnings` block rules that match `global_instructions` (`cosine <= 0.14`). Deduplicated learning writes block or merge paraphrases that share user evidence (`cosine <= 0.24`). Write responses include non-blocking overlap warnings (`cosine <= 0.32`). `krakozhia learnings hook` sorts injected learnings and resources by ID for stable prompt-prefix caching. The desktop Learnings view shows similar existing learnings on candidate cards, selects overlapping `candidate` and `active` learnings to synthesize one merged rule with Vertex AI `gemini-helium` (`KnowledgeService.DraftLearningMerge` and `KnowledgeService.ApplyLearningMerge`), and archives active learnings.

## How Decisions and Learnings Work

Project documents link and supersede older specs across multi-hop chains using nearest-neighbor peer selection, while collaboration and language learnings pass five automated gates before reaching `SessionStart` hooks and MCP tools.

![How decisions and learnings are made, verified, and delivered](docs/diagrams/decision-lifecycle.svg)

## How Ranking Weights Work

Hybrid retrieval multiplies reciprocal rank fusion (`k=60`) by whole-day recency decay (`[0.70, 1.00]`), a `0.65x` confirmed supersede penalty (`0.85x` for speculative `possible_supersedes`), a `0.85x` closed GitHub penalty, and a `1.08x` 1-hop graph boost. Cross-encoder reranking reorders the overfetched candidate pool in log-odds space (`sigmoid(logit + ln(prior))`) and preserves recency, supersede, closed, and graph priors before post-rerank document deduplication.

![Hybrid ranking weights for newer vs older and superseded decisions](docs/diagrams/ranking-weights.svg)

## Interactive Notebook

[![Open In Colab](https://colab.research.google.com/assets/colab-badge.svg)](https://colab.research.google.com/github/rustatian/krakozhia/blob/main/docs/notebooks/krakozhia_ai_memory_search_colab.ipynb)

Explore the retrieval pipeline step by step in [docs/notebooks/krakozhia_ai_memory_search_colab.ipynb](docs/notebooks/krakozhia_ai_memory_search_colab.ipynb). The notebook implements tokenization, an inverted index, TF-IDF and Okapi BM25 from scratch with interactive parameter sliders, vector cosine similarity, Reciprocal Rank Fusion (RRF), recency decay, information retrieval evaluation metrics, and a live `rank-bm25` plus neural embeddings playground.

## Interactive Code Reviews

`krakozhia` hosts interactive GitHub-style pre-push code reviews with durable multi-agent audits orchestrated on Temporal. In Step 1, `krakozhia review push` uploads the Git diff and full before/after file snapshots from the workspace as a draft revision over gRPC with gzip compression (with optional `--design-doc <doc_id>` to link a stored design document). In Step 2, the coding agent calls MCP `save_review_notes` to attach `design_doc_id` (rendered directly in the Overview tab across all revisions without duplicating Markdown), `summary_md` for the full `Base -> HEAD` diff, `step_summary_md` for `Rev N -> Rev N+1` changes on revision 2 and later, test results, file reading order, and an optional structured `diagram`. Promoting Revision 1 marks the revision ready, returns its `krakozhia://reviews/<id>` deep link, and automatically starts a full durable Temporal `ReviewAuditWorkflow` when `KRAKOZHIA_TEMPORAL_ADDRESS` is configured. Promoting Revision 2 or later automatically starts a delta audit against the latest audited prior revision when one exists; pass `skip_audit: true` to `save_review_notes` to opt out for a revision. A standalone activity worker (`krakozhia review worker --workflow-worker=false`) fetches a unified audit context bundle (`ReviewService.GetReviewAuditContext` with snapshots, deterministic file bundles in `BUNDLES.md`, linked design document, global instructions, active learnings, and prior revision triage verdicts) and executes independent `agy` and `codex` reviewer sessions in parallel with full read-only `krakozhia` KB access, mandatory self-reflection and line-anchor verification, streaming progress heartbeats, and structured findings (including dedicated `simplification` and `dead_test` categories). The main implementing agent wakes over the gRPC event stream (`krakozhia review watch <id>`), reads findings with `get_review_findings`, challenges weak findings with up to 1 rebuttal round via `challenge_review_finding`, and submits a deduplicated triage shortlist via `triage_review_findings`. In the macOS desktop app, reviewers inspect full-width unified or split diffs, post inline questions on any line range, ask `agy` or `codex` follow-up questions, persist per-finding fix-queue decisions, inspect dismissed findings, and submit an approved fix list that wakes the main implementing agent to apply those fixes and record `mark_findings_fixed`.

When `KRAKOZHIA_TEMPORAL_ADDRESS` and `KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER=true` are set on `krakozhia serve`, the server runs the pure-Go `krakozhia-review-workflow` worker in-process using direct service callbacks. Review Graph workflows require `KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER=true` on `krakozhia serve`, while standalone pods run `krakozhia review worker --workflow-worker=false --reviewers agy` or `krakozhia review worker --workflow-worker=false --reviewers codex` to poll only their assigned activity queue and dial the optional internal plaintext gRPC listener (`KRAKOZHIA_GRPC_INTERNAL_LISTEN=:9091`, exposed only on a ClusterIP Service). Each audit executes a multi-stage Review Graph stored in `review_audit_runs`, `review_audits.graph_edges_json`, and `review_findings` (`node_key`, `found_by_nodes`, `anchor_verified`). Stage 0 runs the deterministic Go Gate (`PlanAuditGate`) inside `krakozhia serve` to count non-doc changed files and lines (across full or delta diffs) and build deterministic `B1`, `B2`, ... bundles via `internal/reviewwf/bundles.go`. On tiny diffs (`non_doc_files <= 2` and `changed_lines <= 60`), the workflow skips the planner and runs `codex:full` and `agy:general` (`gemini-helium-xhigh`) in parallel. On standard diffs, Stage 1 starts the `planner` (`gemini-4-neon-high` on `krakozhia-review-agy`) in parallel with `codex:full` (`gpt-6.3-astra` with `--subagents` and reasoning effort `ultra` via `-p krakozhia-ultra` on `krakozhia-review-codex`). The planner selects 1 to 4 specialist lenses from the fixed 5-lens catalog (`agy:correctness-security`, `agy:standards-simplification`, `agy:tests-verification`, `agy:performance-systems`, `agy:infra-ops`), or falls back deterministically if planning fails, and specialist nodes run on `gemini-helium-xhigh` on `krakozhia-review-agy` in isolated `agent-<node_key>` directories guarded by a `.snapshot-complete-<audit_id>` marker. Stage 2 runs deterministic Go anchor verification (`ValidateAuditAnchors`) and either skips `synthesizer` when raw findings are zero or runs `SynthesizeAudit` (`gemini-helium-medium` on a warm `agy` pod) to cluster duplicates (`duplicate_of_id`, `found_by_nodes`) and auto-dismiss unrecoverable or previously dismissed findings while preserving raw rows. Pass 2 follow-ups and node retries target the originating `(audit_id, node_key)` session (passing only `-m` on `codex exec resume`). On `SIGTERM`, activity workers stop polling new tasks immediately and drain in-flight CLI turns for up to 30 minutes while keeping explicit Temporal cancellations immediate.

Database-backed multi-file review skills are stored in PostgreSQL (`review_skills` and `review_skill_files`). Use `krakozhia skills sync` to validate `SKILL.md` frontmatter, upload skill directories with optional per-skill `overlay_md`, and scope skills by project, language, file path pattern, and lens. `ReviewService.GetReviewAuditContext` and `TutorialService.GetTutorialContext` return only enabled skills that match the target project, languages, file paths, and lens (or general and language-agnostic skills). Both review and tutorial workers share `internal/workerskills` to cache those skills on disk by SHA-256 content hash, release stale hash directories only after active workspaces close, and give database skills precedence over local host skills.

When no local `--repo-map` checkout is provided and `git` is installed, `krakozhia review worker` shallow-fetches the requested revision's `base_sha` from GitHub in the Go parent process using a temporary `GIT_ASKPASS` helper (`KRAKOZHIA_WORKER_GITHUB_TOKEN` or `KRAKOZHIA_WORKER_GITHUB_TOKENS`), strips `.git/`, overlays snapshot files into a content-addressed read-only workspace directory with lease-based retention cleanup, and falls back to snapshot-only mode if fetching fails or revision `base_sha` metadata is absent. Both `reviewworker` and `tutorialworker` filter child CLI environments through an allowlist (`internal/workerenv`) so GitHub tokens and unrelated host credentials never reach child CLIs, treat submitted review content and checkouts as untrusted data, and warn when global `AGENTS.md` exceeds 32 KiB. In addition, `reviewworker` runs `agy` with `--no-server` and omits duplicate `AGENTS.md` inlining for Codex; `krakozhia learnings hook` also warns on stderr when injected session learnings exceed 32 KiB. Single-reviewer worker container images live in `deploy/docker/Dockerfile.worker-agy` and `deploy/docker/Dockerfile.worker-codex` with `go-modern-guidelines` `v0.1.1` pre-built, and the tutorial worker container image (Go, Rust, `agy`, and `go-modern-guidelines` `v0.1.1`) lives in `deploy/docker/Dockerfile.worker-tutorial`.

## Interfaces

| Endpoint | Auth | Purpose |
| :--- | :--- | :--- |
| `/mcp` | Bearer token | Streamable HTTP MCP server for Claude Code, Antigravity, Codex, and OpenCode, including read-only GitHub tools `list_github_repos`, `list_github_items`, and `get_github_item` |
| `POST /webhooks/github` (`:8082` via `KRAKOZHIA_WEBHOOK_LISTEN`, public host `hooks.rustatian.me`) | `X-Hub-Signature-256` (HMAC-SHA256) | Isolated read-only GitHub App webhook intake with fail-closed owner and repo allowlists, delivery deduplication, a 5 MiB body limit, a 3s processing timeout, and trusted-CIDR `X-Forwarded-For` per-IP (20/s, burst 60) and global (50/s, burst 200) rate limits; never serves `/mcp`, `/healthz`, or `/metrics` |
| gRPC `:9090` (`krakozhia.v1.*`) | Bearer token (`authorization` metadata) | HTTP/2 gRPC server for the macOS GPUI desktop client (`desktop/`), CLI binary, hooks, workers, `OpsService`, `WorkspaceService`, `KnowledgeService`, `GitHubService` (including `WatchGitHubEvents` streaming), `ReviewService`, and `TutorialService`, generated from `proto/krakozhia/v1/` and canonical Buf image `proto/krakozhia.binpb` |
| gRPC `:9091` (optional internal) | Bearer token (`authorization` metadata) | Optional plaintext ClusterIP-only gRPC listener (`KRAKOZHIA_GRPC_INTERNAL_LISTEN`) for in-cluster workers; exposes the same `krakozhia.v1.*` services and unauthenticated `grpc.health.v1.Health` |
| gRPC `:9090` (`grpc.health.v1.Health`) | None | Unauthenticated standard gRPC health checks |
| `/healthz`, `/metrics` | None | Health probes and Prometheus metrics (including `krakozhia_github_webhooks_total` and `krakozhia_github_reconcile_total`) |

### Live GitHub Webhooks and Reconciliation

When `KRAKOZHIA_WEBHOOK_LISTEN` is set, `krakozhia serve` starts an isolated webhook listener (for example `:8082`) apart from `:8080`, `:9090`, and `:9091`. Webhook startup requires `KRAKOZHIA_GITHUB_WEBHOOK_SECRET` and `KRAKOZHIA_GITHUB_ALLOWED_OWNERS`. GitHub App mode requires both `KRAKOZHIA_GITHUB_APP_ID` and `KRAKOZHIA_GITHUB_APP_PRIVATE_KEY`, plus `KRAKOZHIA_GITHUB_ALLOWED_OWNERS`. The GitHub App uses read-only permissions: `Metadata`, `Pull requests`, `Issues`, `Checks`, `Commit statuses`, `Discussions`, and `Contents`. Public ingress exposes only `POST /webhooks/github` (`hooks.rustatian.me` at `10.5.0.15:443` forwarding to `:8082`). It never exposes `/mcp`, `/healthz`, `/metrics`, `:8080`, `:9090`, or `:9091`. Webhook ingestion and reconciliation skip owners outside `KRAKOZHIA_GITHUB_ALLOWED_OWNERS`. They also skip repositories outside optional `KRAKOZHIA_GITHUB_ALLOWED_REPOS` entries for an owner. These checks run before token minting or PostgreSQL writes. The webhook handler verifies `X-Hub-Signature-256` with HMAC-SHA256. It deduplicates deliveries by ID in `github_webhook_deliveries` and updates `github_installations`, `github_repos`, `github_items`, `github_comments`, and `github_check_runs`. It redacts synced text with `secrets.Redact` and queues coalesced async hydration for missing parent repos or items. It also publishes `TopicGitHub` deltas over `eventbus` to `GitHubService.WatchGitHubEvents`. Webhook upserts keep stored GraphQL-only fields (`issue_type`, `parent_number`, `sub_issues_total`, `sub_issues_completed`) and preserve the 12-field `HashGitHubItem` formula. Check, comment, and review updates do not enqueue `embed_github_item` jobs. A 30m App reconciler (`KRAKOZHIA_GITHUB_RECONCILE_INTERVAL`) sweeps allowlisted installations with RS256 App JWTs signed with the Go standard library. It backfills details for all open and draft items and for closed or merged items updated in the last 14 days. It prunes webhook deliveries older than 14 days and orphan check runs older than 30 days. It replaces the 2h PAT fallback syncer when App auth is configured. Agents read live GitHub data over MCP with `list_github_repos` (`owner`, `project`, `include_archived`, `query`) and `list_github_items` (`owner`, `repo`, `project`, `kind`, `state`, `query`, `limit`, `cursor`, including comment full-text search). They fetch one item with `get_github_item` (`id`, or `repo` and `number`), which truncates comment `diff_hunk` values to 1,200 runes.

## Quick Start

### Server (Kubernetes)

See [deploy/k8s/README.md](deploy/k8s/README.md) for prerequisites, Secret setup, and Gateway API routing:

```sh
kubectl apply -k deploy/k8s/krakozhia
```

### CLI and Hooks

Install the CLI binary into `~/.local/bin`:

```sh
go install .
```

Create `~/.config/krakozhia/config.json` with mode `0600` (or set `KRAKOZHIA_API_TOKEN` in your environment):

```json
{
  "url": "https://kb.example.com",
  "grpc_url": "grpcs://grpc.example.com:9090",
  "token": "<bearer-token>",
  "max_distance": 0.42,
  "min_text_score": 0.75,
  "min_rerank_score": 0.0,
  "max_pointers": 3,
  "source_agent": "antigravity"
}
```

`grpc_url` (or `KRAKOZHIA_GRPC_URL`) is optional and defaults to `url` when omitted. Set it when the CLI and workers dial the `:9090` gRPC endpoint separately from `url` (`grpcs://`, `grpc://`, `h2c://`, `https://`, `http://`, or `host:port`).

Configure hooks to inject active learnings and cross-project memory automatically:

- **Antigravity (`~/.gemini/config/hooks.json`)**: Inject active general, project, and detected workspace language learnings on `SessionStart` and re-inject them after compaction on `PreInvocation` (with a local fallback cache under `~/.local/state/krakozhia/` when the server is unreachable):

```json
{
  "krakozhia-learnings": {
    "SessionStart": [
      {
        "type": "command",
        "command": "krakozhia learnings hook --format antigravity",
        "timeout": 4
      }
    ],
    "PreInvocation": [
      {
        "type": "command",
        "command": "krakozhia learnings hook --format antigravity",
        "timeout": 4
      }
    ]
  }
}
```

- **Claude Code ([hooks/hooks.json](hooks/hooks.json))**: Wire `SessionStart` (`krakozhia learnings hook --format claude`), `UserPromptSubmit` (`krakozhia recall`), and async `Stop` (`krakozhia sync`), along with the `krakozhia` skill under `skills/krakozhia/`.
- **Agent skill (`skills/krakozhia/SKILL.md`)**: Symlink `skills/krakozhia` into `~/.gemini/config/skills/krakozhia` so Antigravity main sessions and subagents discover all `krakozhia` MCP tools and CLI fallback commands.

### Desktop App (macOS)

The native macOS GPUI client in `desktop/` connects to gRPC `:9090` with Keychain auth. It streams `WorkspaceService.WatchWorkspace` into `WorkspaceStore` for a real-time Dashboard, inline candidate learning triage, project detail workbenches, and live code reviews, tutorials, and GitHub inboxes with searchable multi-select filtering and segmented status tabs. The flat `38px` titlebar has clickable breadcrumbs and `NavHistory` navigation with intra-view Back and Forward support for code jumps. The borderless sidebar groups links with live badges, active shortcuts, and a footer health popover beside a raised content panel styled with OpenCode light and dark themes, a `Cmd+K` command palette, and `DesktopAssets` vector icons. The `GitHub` rail section displays an open PR count badge fed by `WorkspaceService.WatchWorkspace`. It opens `GitHubView` with Pull Requests, Issues, and Repositories tabs, Open, Draft, Merged, Closed, and All state filters, owner and repo scoping, and search. `GitHubView` and `GitHubItemDetailView` receive live delta updates over `GitHubService.WatchGitHubEvents`. `GitHubItemDetailView` shows the Markdown body, Mermaid diagrams, check-run breakdown, comments, and inline review threads with diff hunks. The desktop app handles `krakozhia://github` and `krakozhia://github/{owner}/{repo}/{pr|issue|discussion}/{number}` deep links. `ProjectDetailView` displays GitHub check, branch, and review badges. Inside the review workbench, a resizable compacted file tree shows compacted directory rows and status indicators next to unified or split diffs with change bars, full-line hover, hunk navigation, severity decorations, and gutter markers, alongside inline comments, multi-agent audits, a findings queue with node filter pills, multi-node agreement badges, and anchor verification badges, a live Review Graph tab with node status cards and per-node retry controls, native GPUI `DrawList` Mermaid and DAG diagrams, in-place `WatchReviewEvents` updates, and macOS notifications. Inside the Learn the PR tutorial workbench, readers inspect overview diagrams, primary sources, and general Q&A, or navigate steps in Guided, Diff, Full, and Build modes with interactive explorers and verification checks inside resizable panes. Readers can open linked PR files directly from omitted items, stream `.tar.gz` archives, and receive live `WatchTutorialEvents` deltas. `GetProjectDetail` workbenches present project records and jump into pre-filtered lists. Revisioned Document and Note Markdown viewers render native GPUI `DrawList` Mermaid diagrams next to `ListLinks` and `FindRelated` records. Global Instructions support Rendered, Raw, and Edit modes over gRPC. Prompts provide a searchable read-only catalog. Resources and Learnings support full creation, editing, deletion, overlap badges, and a 2-step AI merge. An `OpsService.WatchJobs` monitor tracks active background jobs in real time. Install Xcode `MetalToolchain` before you build (`xcodebuild -downloadComponent MetalToolchain`). Package the macOS `.app` bundle with `krakozhia://` URL scheme registration by running `cargo bundle --release` inside `desktop/`. Run or test the desktop crate with Cargo:

```sh
cargo run --manifest-path desktop/Cargo.toml
cargo test --manifest-path desktop/Cargo.toml
```

## CLI Reference

| Command | Purpose |
| :--- | :--- |
| `krakozhia help [command...] [--all]` | Show grouped CLI help, command details, or the full command and flag reference (`--all`) without requiring config |
| `krakozhia serve` | Run the gRPC server (`:9090`, optional internal plaintext `:9091`), HTTP MCP/health/metrics server (`:8080`), optional isolated GitHub webhook listener (`:8082`), optional in-process review workflow worker, Vertex AI enrichment workers, and GitHub App reconciler (`30m`) or PAT syncer (`2h`) |
| `krakozhia admin reembed [--target T] [--batch-size N] [--after ID]` | Recompute vector embeddings across all five vector tables and reset the global rule cache |
| `krakozhia search [--project P] [--kind note\|doc\|github\|learning\|resource] [--type T] [--tag G] [--state S] [-k N] [--rerank] <query>` | Run hybrid search and print matching pointers with snippets |
| `krakozhia related [--kind doc\|note\|github\|learning\|resource] [--depth N] [-k N] <id>` | Show multi-hop graph links and semantic nearest neighbors for a record |
| `krakozhia save --name N --type <spec\|plan\|report\|guide\|decision> [--project P] [--expected-revision N] <file>` | Secret-scan and upload a Markdown document revision |
| `krakozhia show [--revision N] [--note] <id>` | Print a document, section (`<id>#<index>`), or memory note |
| `krakozhia list [--project P] [--type T] [-k N]` | List stored documents |
| `krakozhia instructions <push\|pull\|get> [options]` | Upload, pull to `~/.gemini/AGENTS.md`, or print versioned global instructions |
| `krakozhia learnings <list\|save\|approve\|reject\|project\|languages\|hook\|delete> [options]` | List, save, approve, reject, assign project or languages, inject SessionStart/PreInvocation learnings and curated reading resources, or delete collaboration learnings |
| `krakozhia resources <list\|get\|save\|delete> [options]` | List, show, save, or delete curated reading resources scoped by project, languages, and topics |
| `krakozhia skills <sync\|list\|show\|delete> [options]` | Validate and sync multi-file review skills to PostgreSQL with per-skill overlays and scope metadata, or list, inspect, and delete stored skills |
| `krakozhia bench <record\|query\|compare> ...` | Record, filter, or compare structured numeric benchmarks |
| `krakozhia review <push\|list\|watch\|audit\|worker\|delete> [options]` | Push pre-push code snapshots, list reviews, wait for live gRPC events, trigger AI audits, run the Temporal reviewer worker (`--workflow-worker=false` for activity-only pods), or delete a review |
| `krakozhia tutorial <push\|list\|watch\|delete\|worker> [options]` | Push commit tutorials, list or delete tutorials, wait for live tutorial gRPC events, or run the local tutorial worker |
| `krakozhia project <merge\|aliases\|alias\|unalias> [args]` | Merge duplicate projects and manage canonical project aliases |
| `krakozhia sync` | Sync `~/.claude/projects/*/memory/*.md` notes to the server |
| `krakozhia sync-chats [--since 30d] [--all] [--agent claude\|antigravity\|codex\|opencode] [--id ID] [--limit N] [--retry-failed] [--dry-run]` | Redact and ingest finished (or `--id` targeted) chat transcripts for async learning extraction |
| `krakozhia sync-github` | Trigger an immediate GitHub issues and PRs sync pass |
| `krakozhia recall` | Claude Code `UserPromptSubmit` hook that prints up to 3 non-superseded gated pointers |
| `krakozhia eval [--rerank] [--kind note\|doc\|github\|learning\|resource\|""] [-k N] [--max-distance F] [--min-text-score F] [--min-rerank-score F] <testset.jsonl>` | Measure recall@K, MRR, NDCG@K, false-injection rate, degraded fallback counts, and latency across search forms |

<details>
<summary><strong>Server environment variables (<code>krakozhia serve</code>)</strong></summary>

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `KRAKOZHIA_DB_DSN` | required | PostgreSQL connection string |
| `KRAKOZHIA_API_TOKEN` | required | Bearer token for `/mcp` and `krakozhia.v1.*` gRPC services |
| `KRAKOZHIA_LISTEN` | `:8080` | HTTP listen address |
| `KRAKOZHIA_GRPC_LISTEN` | `:9090` | gRPC listen address |
| `KRAKOZHIA_GRPC_INTERNAL_LISTEN` | empty | Optional plaintext ClusterIP-only gRPC listen address (for example `:9091`, Bearer auth) |
| `KRAKOZHIA_GRPC_TLS_CERT` | empty | Optional PEM TLS certificate file for `:9090` gRPC (hot-reloaded on renewal; requires `KRAKOZHIA_GRPC_TLS_KEY`) |
| `KRAKOZHIA_GRPC_TLS_KEY` | empty | Optional PEM TLS private key file for `:9090` gRPC (hot-reloaded on renewal; requires `KRAKOZHIA_GRPC_TLS_CERT`) |
| `KRAKOZHIA_PUBLIC_URL` | `krakozhia://` | Canonical base URL for review and tutorial links (defaults to `krakozhia://`; also accepts `http` or `https` URLs) |
| `KRAKOZHIA_VERTEX_PROJECT` | empty | GCP project ID for Vertex AI inference and Discovery Engine reranking (omit to run without inference) |
| `KRAKOZHIA_VERTEX_LOCATION` | `global` | Vertex AI location for Gemini Helium, `gemini-embedding-2`, and Discovery Engine Ranking |
| `KRAKOZHIA_INFERENCE_TIMEOUT` | `60s` | Request timeout for Vertex AI and Discovery Engine calls |
| `KRAKOZHIA_EMBED_MODEL` | `gemini-embedding-2` | Vertex AI embedding model (1024-dim MRL output) |
| `KRAKOZHIA_CHAT_MODEL` | `gemini-helium` | Vertex AI chat model (`thinkingLevel: LOW`) for document/note metadata, peer links, and learning extraction/verification |
| `KRAKOZHIA_RERANK_MODEL` | `semantic-ranker-default-004` | Discovery Engine cross-encoder rerank model |
| `GOOGLE_APPLICATION_CREDENTIALS` | empty | Path to GCP service account key JSON (or use standard ADC) |
| `KRAKOZHIA_ENRICH_WORKERS` | `1` | Background enrichment worker count |
| `KRAKOZHIA_WEBHOOK_LISTEN` | empty | Optional isolated GitHub webhook HTTP listen address (for example `:8082`; requires `KRAKOZHIA_GITHUB_WEBHOOK_SECRET` and `KRAKOZHIA_GITHUB_ALLOWED_OWNERS`) |
| `KRAKOZHIA_GITHUB_WEBHOOK_SECRET` | empty | HMAC-SHA256 secret for `X-Hub-Signature-256` verification on `POST /webhooks/github` |
| `KRAKOZHIA_WEBHOOK_TRUSTED_PROXY_CIDRS` | empty | Comma-separated IPv4 or IPv6 CIDR prefixes trusted for right-to-left `X-Forwarded-For` client IP extraction on `:8082` |
| `KRAKOZHIA_GITHUB_APP_ID` | empty | Numeric GitHub App ID for read-only RS256 JWT authentication (requires `KRAKOZHIA_GITHUB_APP_PRIVATE_KEY` and `KRAKOZHIA_GITHUB_ALLOWED_OWNERS`) |
| `KRAKOZHIA_GITHUB_APP_PRIVATE_KEY` | empty | PKCS#1 or PKCS#8 RSA private key PEM for the GitHub App (requires `KRAKOZHIA_GITHUB_APP_ID`) |
| `KRAKOZHIA_GITHUB_ALLOWED_OWNERS` | empty | Fail-closed comma-separated GitHub owner allowlist required for webhook ingestion and GitHub App reconciliation |
| `KRAKOZHIA_GITHUB_ALLOWED_REPOS` | empty | Optional comma-separated `owner/repo` allowlist restricting specific allowlisted owners |
| `KRAKOZHIA_GITHUB_RECONCILE_INTERVAL` | `30m` | GitHub App reconciliation sweep interval |
| `KRAKOZHIA_GITHUB_OWNERS` | empty | Comma-separated GitHub orgs or users to sync in PAT fallback mode |
| `KRAKOZHIA_GITHUB_REPOS` | empty | Comma-separated standalone `owner/repo` entries to sync in PAT fallback mode |
| `KRAKOZHIA_GITHUB_TOKEN` | empty | Default GitHub read-only token for PAT fallback polling when App auth is unset (also kept in deployment secrets to supply worker `base_sha` overlays via `KRAKOZHIA_WORKER_GITHUB_TOKEN`) |
| `KRAKOZHIA_GITHUB_TOKENS` | empty | Per-owner `owner=token` overrides for PAT fallback polling |
| `KRAKOZHIA_GITHUB_SYNC_INTERVAL` | `2h` | GitHub polling interval in PAT fallback mode |
| `KRAKOZHIA_GITHUB_CLOSED_LOOKBACK_DAYS` | `90` | Days of recently closed issues and PRs to ingest |
| `KRAKOZHIA_TEMPORAL_ADDRESS` | empty | Optional Temporal frontend `host:port` for durable multi-agent code review workflows |
| `KRAKOZHIA_TEMPORAL_NAMESPACE` | `default` | Temporal namespace for review audit workflows |
| `KRAKOZHIA_TEMPORAL_TASK_QUEUE` | `krakozhia-review-workflow` | Temporal workflow task queue name |
| `KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER` | `false` | Run the pure-Go `krakozhia-review-workflow` worker in-process (`true` or `false`; requires `KRAKOZHIA_TEMPORAL_ADDRESS`) |
| `KRAKOZHIA_TEMPORAL_UI_URL` | empty | Optional Temporal Web UI base URL for workflow deep links in the desktop review workbench |

</details>

## MCP Client Setup

<details open>
<summary><strong>Claude Code</strong></summary>

```sh
claude mcp add --transport http --scope user krakozhia https://kb.example.com/mcp \
  --header "Authorization: Bearer ${KRAKOZHIA_API_TOKEN}"
```

See [hooks/hooks.json](hooks/hooks.json) for the `SessionStart`, `UserPromptSubmit`, and `Stop` hook entries.

</details>

<details>
<summary><strong>Antigravity / Gemini (<code>mcp_config.json</code>)</strong></summary>

```json
{
  "mcpServers": {
    "krakozhia": {
      "serverUrl": "https://kb.example.com/mcp",
      "headers": {
        "Authorization": "Bearer ${KRAKOZHIA_API_TOKEN}"
      }
    }
  }
}
```

Add the `krakozhia-learnings` `SessionStart` and `PreInvocation` hooks shown in [CLI and Hooks](#cli-and-hooks) to `~/.gemini/config/hooks.json`.

</details>

<details>
<summary><strong>Codex (<code>~/.codex/config.toml</code>)</strong></summary>

```toml
[mcp_servers.krakozhia]
url = "https://kb.example.com/mcp"
bearer_token_env_var = "KRAKOZHIA_API_TOKEN"
```

</details>

<details>
<summary><strong>OpenCode (<code>opencode.json</code>)</strong></summary>

```json
{
  "mcp": {
    "krakozhia": {
      "type": "remote",
      "url": "https://kb.example.com/mcp",
      "headers": {
        "Authorization": "Bearer {env:KRAKOZHIA_API_TOKEN}"
      }
    }
  }
}
```

</details>
