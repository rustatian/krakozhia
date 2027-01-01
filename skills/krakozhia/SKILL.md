---
name: krakozhia
description: Publish Temporal-native pre-push code reviews via the krakozhia CLI, query the hybrid knowledge base and review history via MCP, and upload the review skills bundle.
---

# Krakozhia Code Reviews

Use the `krakozhia` CLI for code reviews and skills bundle uploads, and `krakozhia` MCP tools for the hybrid knowledge base (11 KB tools at `http://127.0.0.1:8080/mcp`). Temporal Frontend gRPC runs locally at `http://127.0.0.1:7233` (Web UI at `http://127.0.0.1:8233`) without auth tokens. RustFS S3 runs locally at `http://127.0.0.1:9000` (Console at `http://127.0.0.1:9001`) and auto-loads SigV4 credentials from `~/.config/krakozhia/s3-access-key` and `~/.config/krakozhia/s3-secret-key` (or `XDG_CONFIG_HOME/krakozhia/*`), overridable via `KRAKOZHIA_S3_ACCESS_KEY` / `KRAKOZHIA_S3_SECRET_KEY` or `*_FILE`. Endpoint overrides use `KRAKOZHIA_TEMPORAL_ADDRESS`, `KRAKOZHIA_TEMPORAL_NAMESPACE`, `KRAKOZHIA_TEMPORAL_TASK_QUEUE`, and `KRAKOZHIA_S3_ENDPOINT`. Run `krakozhia help` or `krakozhia <command> --help` for exact flags.

## Review Workflow

1. **Simplify first:** Apply net-less-code simplification and verify tests before pushing a review.
2. **Push snapshot and wait:** Run `krakozhia push [review_id] [--base REF] [--summary TEXT]` in the background. It detects any open review for the current repo/branch, packs `repo/`, `before/`, `diff.patch`, `delta.patch` (Revision 2+ unless rebased), and `meta.json` into `reviews/{id}/rev-{n}-{attempt}.tar.zst` in RustFS, runs Stage 0 locally, prints `review_id=<id> revision=<n>` to stderr, and polls until `fixes_approved`, `approved`, or `failed` (JSON on stdout).
3. **Apply approved fixes or handle false positives:** On `fixes_approved`, inspect every finding against real source code, callers, and tests. Apply valid fixes, commit, push, and run `krakozhia push [--summary "..."]` for Revision N+1 (which marks prior approved findings fixed in `PRIOR_DECISIONS.md` and `kb_review_stats`). For a false positive, explain the proof to the user; the user can press `a` in `ktui` to approve directly. For a stacked PR whose base merged and was deleted, pass `--base <rev1-base-sha>`. For follow-up commits after an `approved` review closes, run `krakozhia push --base <approved-head-sha>`.
4. **Krakozhia merge deltas:** On `approved` (excluding release PRs), follow the base `gh pr merge` rule in global `AGENTS.md`, plus: verify `revision.head_sha` matches PR `HEAD`; wait ~10 seconds after `git push` so GitHub registers checks (`gh pr checks <N> --watch` exit code `8` means pending); run `gh pr review <N> --approve` (no body) for external-author PRs under `REVIEW_REQUIRED`; when merging from a temporary `git worktree` while the primary checkout holds another branch, remove the worktree first, run `cd /tmp && gh pr merge <N> -R <owner/repo> --merge --delete-branch --subject "<PR title>"`, fetch in primary, confirm `merge-base --is-ancestor`, and delete the local branch; when merging a stacked PR base, omit `--delete-branch`, retarget the child (`gh pr edit <child> --base master`), then delete the merged remote and local branches.

## Other Commands

- **Build, install, test:** `make up`, `make down`, `make ps`, and `make logs` manage the local Docker Compose stack (`compose.yaml`); `make build` (or `build-kb`, `build-workflow`, `build-worker`, `build-lsp`) rebuilds local images; `make restore` restores the migration backup; `make temporal ARGS="workflow list"` runs `temporal` CLI commands against the local server. `make install` (or `install-cli`, `install-ktui`) installs local binaries; `make sync-skills` uploads `skills/bundle.tar.zst`; `KRAKOZHIA_TEST_DSN=<pg19-dsn> make test` runs workspace and PG19 tests (use a port other than `5432`, which Compose Postgres binds); `ktui [review_id]` opens reviews inside Rex (`OSC 7501`, `OSC 7577`).
- **Reconnect:** `krakozhia watch <id>` re-attaches after restart and prints pretty JSON on `fixes_approved`, `approved`, or `failed`.
- **Skills bundle:** `krakozhia skills upload [--manifest review-skills/manifest.json] [--dry-run]` validates frontmatter, `GLOBAL_RULES.md`, and `repo_patterns`, then uploads `skills/bundle.tar.zst`. Workers refresh by RustFS ETag and write `GLOBAL_RULES.md` to `$HOME/.gemini/AGENTS.md`.
- **Knowledge Base (11 MCP tools):** `kb_list_projects`, `kb_upsert_project`, `kb_save_doc`, `kb_get_doc`, `kb_list_docs`, `kb_search`, `kb_record_benchmark`, `kb_query_benchmarks`, `kb_get_review`, `kb_search_reviews`, `kb_review_stats` on `/mcp`. Hybrid search uses `gemini-embedding-2` (1536-dim `pgvector` HNSW), `tsvector` FTS, and `pg_trgm` with RRF fusion. Use the lowercase GitHub repo short name as `slug`, set `parent_slug` (`rapira`, `roadrunner`) for hierarchy, keep `repo_full_name` (`owner/repo`) unique, reserve `general` for non-repo entries, and call `kb_list_projects` when unsure. Keep personal `AGENTS.md`, rules, hooks, and host skills in `dotfiles/ai/`, and remote review skills in `review-skills/`, not KB docs.
- **Services:** `krakozhia-workflow` polls `krakozhia-review-workflow` (`ReviewWorkflow` with Stage 0b `prepare_lsp_workspace`, in-process audit passes, best-effort `delete_lsp_workspace` cleanup on approval, and `sync_review_to_kb` HTTP sync to `KRAKOZHIA_KB_URL`). `krakozhia-lsp` runs as one shared container (`:8090`) with the `lsp-cache` volume serving deterministic diagnostics and 9 read-only LSP and AST MCP tools at `/mcp/{workspace_id}`. `krakozhia-worker` runs Compose-replicated containers (`--concurrency 1 --work-root /work`, default 6 via `KRAKOZHIA_WORKER_REPLICAS`), caches `skills/bundle.tar.zst` by ETag, reads S3 keys from mounted files, runs in `cwd = repo/`, defaults to `gemini-4-neon-high`, stages `STATIC_DIAGNOSTICS.md` and `.agents/mcp_config.json` when `KRAKOZHIA_LSP_URL` is configured, returns outcomes inline via Temporal, and has no DB DSN, KB URL, API token, or GitHub token.

## Local Build and Deploy Flow

Keep `[workspace.package].version` in `Cargo.toml` and `Cargo.lock` aligned on tagged releases. Run `make test` before rebuilding or installing. Confirm zero `Running` workflows (`make temporal ARGS="workflow list --query \"ExecutionStatus='Running'\""`) before breaking workflow upgrades, then run the matching local actions:

| What changed | Local action |
| --- | --- |
| `crates/protocol` | `make build && make up && make install` |
| `crates/artifacts` | `make build-worker build-lsp && make up && make install-cli` |
| `crates/kb` or `Dockerfile` (`kb`) | `make build-kb && make up` |
| `crates/workflow` or `Dockerfile` (`workflow`) | `make build-workflow && make up` |
| `crates/worker` or `deploy/docker/Dockerfile.worker` | `make build-worker && make up` |
| `crates/lsp` or `deploy/docker/Dockerfile.lsp` | `make build-lsp && make up` |
| `crates/cli` | `make install-cli` |
| `crates/ktui` | `make install-ktui` |
| `review-skills/**` | `make sync-skills` (uploads `skills/bundle.tar.zst` with `GLOBAL_RULES.md` to local RustFS; workers refresh by ETag) |
| `skills/krakozhia/SKILL.md` | Verify `~/.agents/skills/krakozhia` symlinks to `skills/krakozhia` |

Rebuild `workflow` and `worker` together whenever both change so they stay on the same protocol contract. Check container health with `make ps` and logs with `make logs`.
