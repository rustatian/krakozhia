---
name: krakozhia
description: Publish Temporal-native pre-push code reviews via the krakozhia CLI, query the hybrid knowledge base via MCP, triage findings, and upload the review skills bundle.
---

# Krakozhia Code Reviews

Use the `krakozhia` CLI for code reviews and skills bundle uploads, and `krakozhia` MCP tools for the hybrid knowledge base (8 KB tools at `https://kb.lab.rustatian.me/mcp`). Temporal Frontend gRPC runs at `https://temporal-grpc.lab.rustatian.me` without auth tokens. RustFS S3 runs at `https://s3.lab.rustatian.me` and requires SigV4 credentials (`KRAKOZHIA_S3_ACCESS_KEY` / `KRAKOZHIA_S3_SECRET_KEY` or their `*_FILE` paths) for `review push` and `skills upload` (from a non-fish shell such as `zsh`, run those commands via `fish -lc 'krakozhia ...'` so keychain credentials load from `~/.config/fish/config.fish`). Run `krakozhia help` or `krakozhia <command> --help` for exact flags.

## Review Workflow

1. **Simplify first:** Apply net-less-code simplification and verify tests before pushing a review.
2. **Push snapshot and wait:** Run `krakozhia review push [--review ID] [--project P] [--base REF] [--range A..B] [--working-tree] [--title TEXT] [--summary TEXT | --summary-file FILE] [--step-summary TEXT] [--model MODEL] [--fixed IDS] [--no-wait] [--timeout DUR] [--json]`. The CLI packs the full tracked repository (`repo/`), pre-change files (`before/`), `diff.patch`, and `meta.json` into `reviews/{id}/rev-{n}-{attempt}.tar.zst` in RustFS, evaluates the Stage 0 gate locally, starts or updates `ReviewWorkflow`, and waits until the `AuditPassWorkflow` child workflow finishes (`awaiting_triage`, `awaiting_human`, `failed`, or closed). RustFS automatically expires `reviews/` snapshots after 14 days.
3. **Verify and triage:** Never push Revision `N+1` while an audit is `reviewing`. When `review push` or `review watch` returns `awaiting_triage`, inspect every finding against the real code using `## Triage Verification Rules` below, and run `krakozhia review triage <id> [--audit-id ID] --file triage.json` (or `--stdin`). The JSON payload has `{ "summary_md": "...", "decisions": [{ "finding_id": 1, "triage_status": "confirmed"|"dismissed", "duplicate_of_id": null, "main_agent_note": "..." }] }`. `review triage` submits the `submit_triage` update and waits until the human approves fixes, requests changes, or approves in `ktui`. Whenever a review enters `awaiting_human` without an active waiter (for example after a zero-finding audit or a restart), start `krakozhia review watch <id> --timeout 30m` in the background immediately.
4. **Apply approved fixes:** When `review triage` or `review watch` returns `fixes_approved`, apply only the findings approved in the Fix Queue, push Revision `N+1` with `krakozhia review push --review <id> --step-summary "..." --fixed <id1,id2>`, and repeat until `approved`.
5. **Approve and merge:** When a review reaches `approved` (excluding `release-please`, `roadrunner-gh-app`, and release PRs), treat that approval as explicit merge approval for the PR. Verify `revision.head_sha` matches PR `HEAD`. Mark the draft PR ready (`gh pr ready <N>`), watch CI until all checks pass (`gh pr checks <N> --watch`), rerun only failed runner or infrastructure jobs (`gh run rerun <run-id> --failed`), and merge with `gh pr merge <N> --merge --delete-branch --subject "<PR title>"`. Stop and fix any branch defect before merging.

## Triage Verification Rules

- Treat every reviewer finding as an unverified claim, not an automatic fix order. Never confirm a finding without checking the code first.
- Inspect the real file, callers, tests, and invariants before you set `confirmed` or `dismissed`.
- Verify third-party crate or stdlib runtime premises against pinned source or a real test before confirming a finding.
- Set `confirmed` only for reproducible defects on real code paths or concrete violations of project rules, security boundaries, or specs. State the real trigger and fix scope in `main_agent_note`.
- Set `dismissed` for false positives, misread code, already-guarded paths, speculative edge cases, test-helper-only inputs absent from the repository, YAGNI suggestions, out-of-scope refactors, and cosmetic nits. Cite exact `file:line` evidence in `main_agent_note`.
- **Untouched-file anchor rule:** Do not dismiss a valid untouched-file regression when the reviewer anchored it on the causing diff line inside `repo/<path>` (`anchor_verified = true`) and cited the broken untouched `file:line` in `references[]`.
- Set `duplicate_of_id` when two or more findings share one root cause.
- Wait for `fixes_approved` and apply only the findings that the human approved in the Fix Queue.

## Other Commands

- **Build, install, and test:** Run `make build-push` to build `linux/amd64` Fedora 45 images on BuildKit (`wodka`) and push `kb`, `workflow`, and `worker` to `registry.lab.rustatian.me/krakozhia`. Run `make install` to install `krakozhia` and `ktui`, `make sync-skills` to upload `skills/bundle.tar.zst`, `make test` to run workspace checks and `kb/hooks` tests, and `ktui [review_id]` to open reviews inside Rex (`OSC 7501`, `OSC 7577`).
- **Inspect or watch reviews:** `krakozhia review watch <id> [--timeout DUR] [--ignore-approved]` (always prints JSON; do not pass `--json`) and `krakozhia review list [--project P] [--status S] [-k N] [--json]`. RustFS expires `reviews/` snapshots automatically after 14 days.
- **Review skills bundle:** `krakozhia skills upload [--manifest kb/review-skills.json] [--dry-run] [--json]` validates frontmatter, merges optional overlays into `SKILL.md`, and uploads `skills/bundle.tar.zst`. Workers refresh the cached bundle automatically by RustFS ETag.
- **Knowledge Base (8 MCP tools):** `krakozhia-kb` exposes `kb_list_projects`, `kb_upsert_project`, `kb_save_doc`, `kb_get_doc`, `kb_list_docs`, `kb_search`, `kb_record_benchmark`, and `kb_query_benchmarks` on `/mcp`. Hybrid search uses `gemini-embedding-2` (1536-dim `pgvector` HNSW), `tsvector` FTS, and `pg_trgm` fallback with RRF fusion. Keep `AGENTS.md`, rules, hooks, and skills in `kb/` rather than storing them as KB documents.
- **Workflow host and reviewer workers:** `krakozhia-workflow` runs as a standalone always-on pod polling `krakozhia-review-workflow` (`ReviewWorkflow` and `AuditPassWorkflow`). `krakozhia-worker` runs in KEDA-scaled pods (`--concurrency 1 --work-root /work`, with optional `--cli-bin`, `--cli-mode`, `--cli-arg`), caches `skills/bundle.tar.zst` by ETag, reads S3 credentials from mounted secret files (`KRAKOZHIA_S3_ACCESS_KEY_FILE` and `KRAKOZHIA_S3_SECRET_KEY_FILE`), runs with `cwd = repo/`, defaults to `gemini-4-neon-high`, returns outcomes inline through Temporal, and receives no database DSN, API token, or GitHub token.
