---
name: krakozhia
description: Publish Temporal-native pre-push code reviews via the krakozhia CLI, query the hybrid knowledge base and review history via MCP, and upload the review skills bundle.
---

# Krakozhia Code Reviews

Use the `krakozhia` CLI for code reviews and skills bundle uploads, and `krakozhia` MCP tools for the hybrid knowledge base (11 KB tools at `https://kb.lab.rustatian.me/mcp`). Temporal Frontend gRPC runs at `https://temporal-grpc.lab.rustatian.me` without auth tokens. RustFS S3 runs at `https://s3.lab.rustatian.me` and requires SigV4 credentials (`KRAKOZHIA_S3_ACCESS_KEY` / `KRAKOZHIA_S3_SECRET_KEY` or `*_FILE`) for `push` and `skills upload` (load keychain credentials via `fish -lc`). Endpoint overrides use `KRAKOZHIA_TEMPORAL_ADDRESS`, `KRAKOZHIA_TEMPORAL_NAMESPACE`, `KRAKOZHIA_TEMPORAL_TASK_QUEUE`, and `KRAKOZHIA_S3_ENDPOINT`. Run `krakozhia help` or `krakozhia <command> --help` for exact flags.

## Review Workflow

1. **Simplify first:** Apply net-less-code simplification and verify tests before pushing a review.
2. **Push snapshot and wait:** Run `krakozhia push [review_id] [--base REF] [--summary TEXT]` in the background. It detects any open review for the current repo/branch, packs `repo/`, `before/`, `diff.patch`, `delta.patch` (Revision 2+ unless rebased), and `meta.json` into `reviews/{id}/rev-{n}-{attempt}.tar.zst` in RustFS, runs Stage 0 locally, prints `review_id=<id> revision=<n>` to stderr, and polls until `fixes_approved`, `approved`, or `failed` (JSON on stdout).
3. **Apply approved fixes or handle false positives:** On `fixes_approved`, inspect every finding against real source code, callers, and tests. Apply valid fixes, commit, push, and run `krakozhia push [--summary "..."]` for Revision N+1 (which marks prior approved findings fixed in `PRIOR_DECISIONS.md` and `kb_review_stats`). For a false positive, explain the proof to the user; the user can press `a` in `ktui` to approve directly. For a stacked PR whose base merged and was deleted, pass `--base <rev1-base-sha>`. For follow-up commits after an `approved` review closes, run `krakozhia push --base <approved-head-sha>`.
4. **Krakozhia merge deltas:** On `approved` (excluding release PRs), follow the base `gh pr merge` rule in global `AGENTS.md`, plus: verify `revision.head_sha` matches PR `HEAD`; wait ~10 seconds after `git push` so GitHub registers checks (`gh pr checks <N> --watch` exit code `8` means pending); run `gh pr review <N> --approve` (no body) for external-author PRs under `REVIEW_REQUIRED`; when merging from a temporary `git worktree` while the primary checkout holds another branch, remove the worktree first, run `cd /tmp && gh pr merge <N> -R <owner/repo> --merge --delete-branch --subject "<PR title>"`, fetch in primary, confirm `merge-base --is-ancestor`, and delete the local branch; when merging a stacked PR base, omit `--delete-branch`, retarget the child (`gh pr edit <child> --base master`), then delete the merged remote and local branches.

## Other Commands

- **Build, install, test:** `make build-push` (or `make build-push-kb`, `make build-push-workflow`, `make build-push-worker`, `make build-push-lsp`) builds `linux/amd64` Fedora 45 images on BuildKit (`wodka`) for `registry.lab.rustatian.me/krakozhia` (`TAG` defaults to the exact Git tag on `HEAD`, else `sha-<short>`). `make install` (or `install-cli`, `install-ktui`) installs local binaries; `make sync-skills` uploads `skills/bundle.tar.zst`; `KRAKOZHIA_TEST_DSN=<pg19-dsn> make test` runs workspace and PG19 tests (including `review-skills/manifest.json` validation); `ktui [review_id]` opens reviews inside Rex (`OSC 7501`, `OSC 7577`).
- **Reconnect:** `krakozhia watch <id>` re-attaches after restart and prints pretty JSON on `fixes_approved`, `approved`, or `failed`.
- **Skills bundle:** `krakozhia skills upload [--manifest review-skills/manifest.json] [--dry-run]` validates frontmatter, `GLOBAL_RULES.md`, and `repo_patterns`, then uploads `skills/bundle.tar.zst`. Workers refresh by RustFS ETag and write `GLOBAL_RULES.md` to `$HOME/.gemini/AGENTS.md`.
- **Knowledge Base (11 MCP tools):** `kb_list_projects`, `kb_upsert_project`, `kb_save_doc`, `kb_get_doc`, `kb_list_docs`, `kb_search`, `kb_record_benchmark`, `kb_query_benchmarks`, `kb_get_review`, `kb_search_reviews`, `kb_review_stats` on `/mcp`. Hybrid search uses `gemini-embedding-2` (1536-dim `pgvector` HNSW), `tsvector` FTS, and `pg_trgm` with RRF fusion. Use the lowercase GitHub repo short name as `slug`, set `parent_slug` (`rapira`, `roadrunner`) for hierarchy, keep `repo_full_name` (`owner/repo`) unique, reserve `general` for non-repo entries, and call `kb_list_projects` when unsure. Keep personal `AGENTS.md`, rules, hooks, and host skills in `dotfiles/ai/`, and remote review skills in `review-skills/`, not KB docs.
- **Services:** `krakozhia-workflow` polls `krakozhia-review-workflow` (`ReviewWorkflow` with Stage 0b `prepare_lsp_workspace`, in-process audit passes, best-effort `delete_lsp_workspace` cleanup on approval, and `sync_review_to_kb` HTTP sync to `KRAKOZHIA_KB_URL`). `krakozhia-lsp` runs as one shared Fedora 45 pod (`:8090`) with a `40Gi` cache PVC serving deterministic diagnostics and 9 read-only LSP and AST MCP tools at `/mcp/{workspace_id}`. `krakozhia-worker` runs KEDA-scaled pods (`--concurrency 1 --work-root /work`, max 6 pods), caches `skills/bundle.tar.zst` by ETag, reads S3 keys from mounted files, runs in `cwd = repo/`, defaults to `gemini-4-neon-high`, stages `STATIC_DIAGNOSTICS.md` and `.agents/mcp_config.json` when `KRAKOZHIA_LSP_URL` is configured, returns outcomes inline via Temporal, and has no DB DSN, KB URL, API token, or GitHub token.

## Release and Deploy Flow

Use immutable SemVer Git tags (`vX.Y.Z`). Keep `[workspace.package].version` in `Cargo.toml` and `Cargo.lock` aligned with the tag. Run `make test`, create a signed commit on `main`, create a signed annotated tag (`git tag -s vX.Y.Z -m "vX.Y.Z"`), push `git push origin main vX.Y.Z`, and run the matching actions:

| What changed | Build and local action | Cluster manifest target (`rustatian/infrastructure`) |
| --- | --- | --- |
| `crates/protocol` | Cut tag, `make build-push`, `make install` | Pin tag in `02-deployment.yaml`, `04-workflow.yaml`, `05-worker.yaml` (`seed-cli-auth` and `worker`), and `06-lsp.yaml` |
| `crates/artifacts` | Cut tag, `make build-push-worker`, `make build-push-lsp`, `make install-cli` | Pin tag in `05-worker.yaml` (`seed-cli-auth` and `worker`) and `06-lsp.yaml` |
| `crates/kb` or `Dockerfile` (`kb`) | Cut tag, `make build-push-kb` | Pin tag in `02-deployment.yaml` |
| `crates/workflow` or `Dockerfile` (`workflow`) | Cut tag, `make build-push-workflow` | Pin tag in `04-workflow.yaml` |
| `crates/worker` or `deploy/docker/Dockerfile.worker` | Cut tag, `make build-push-worker` | Pin tag in `05-worker.yaml` (`seed-cli-auth` and `worker`) |
| `crates/lsp` or `deploy/docker/Dockerfile.lsp` | Cut tag, `make build-push-lsp` | Pin tag in `06-lsp.yaml` |
| `crates/cli` | Cut tag, `make install-cli` | None (local binary only) |
| `crates/ktui` | Cut tag, `make install-ktui` | None (local binary only) |
| `review-skills/**` | Run `make sync-skills` | None (uploads `skills/bundle.tar.zst` with `GLOBAL_RULES.md` to RustFS; workers refresh by ETag) |
| `skills/krakozhia/SKILL.md` | Verify `~/.agents/skills/krakozhia` symlinks to `skills/krakozhia` | None (local client skill only) |

Bump `04-workflow.yaml` and `05-worker.yaml` in the same commit whenever both change so ArgoCD upgrades them together. Validate edited manifests with `kubectl apply --dry-run=server --server-side --force-conflicts -f <files>`, push `master`, run `kubectl -n argocd annotate application krakozhia argocd.argoproj.io/refresh=hard --overwrite`, and wait with `kubectl -n krakozhia wait --for=jsonpath='{.spec.template.spec.containers[0].image}'='<image>' deployment/<name>` (plus `.spec.template.spec.initContainers[0].image` for `deployment/krakozhia-review-worker`) and `kubectl -n krakozhia rollout status deployment/<name>`.
