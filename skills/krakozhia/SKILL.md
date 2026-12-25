---
name: krakozhia
description: Publish Temporal-native pre-push code reviews via the krakozhia CLI, query the hybrid knowledge base via MCP, triage findings, and upload the review skills bundle.
---

# Krakozhia Code Reviews

Use the `krakozhia` CLI for code reviews and skills bundle uploads, and `krakozhia` MCP tools for the hybrid knowledge base (8 KB tools at `https://kb.lab.rustatian.me/mcp`). Temporal Frontend gRPC runs at `https://temporal-grpc.lab.rustatian.me` without auth tokens. RustFS S3 runs at `https://s3.lab.rustatian.me` and requires SigV4 credentials (`KRAKOZHIA_S3_ACCESS_KEY` and `KRAKOZHIA_S3_SECRET_KEY`) for `review push`, `review delete`, and `skills upload`. Run `krakozhia help` or `krakozhia <command> --help` for exact flags.

## Review Workflow

1. **Simplify first:** Apply net-less-code simplification and verify tests before pushing a review.
2. **Push snapshot and wait:** Run `krakozhia review push [--review ID] [--project P] [--base REF] [--range A..B] [--working-tree] [--title TEXT] [--design-doc FILE] [--summary TEXT | --summary-file FILE] [--step-summary TEXT] [--model MODEL] [--fixed IDS] [--skip-audit] [--no-wait] [--timeout DUR] [--agent A] [--json]`. The CLI packs the full tracked repository (`repo/`), pre-change files (`before/`), `diff.patch`, `meta.json`, and optional `DESIGN_DOC.md` into `reviews/{id}/rev-{n}-{attempt}.tar.zst` in RustFS, scans changed files, `diff.patch`, and provided Markdown text for secrets, evaluates the Stage 0 gate locally, starts or updates `ReviewWorkflow`, and waits until the `AuditPassWorkflow` child workflow finishes (`awaiting_triage`, `awaiting_human`, `failed`, or closed). Build synthetic test credentials dynamically (for example with `format!`) so secret scanning does not block valid test fixtures.
3. **Verify and triage:** Never push Revision `N+1` while an audit is `reviewing`. When `review push` or `review watch` returns `awaiting_triage`, inspect every finding against the real code using `## Triage Verification Rules` below, and run `krakozhia review triage <id> [--audit-id ID] --file triage.json` (or `--stdin`). The JSON payload has `{ "summary_md": "...", "decisions": [{ "finding_id": 1, "triage_status": "confirmed"|"dismissed", "duplicate_of_id": null, "main_agent_note": "..." }] }`. `review triage` submits the `submit_triage` update and waits until the human approves fixes, requests changes, approves, or archives in `ktui`.
4. **Apply approved fixes:** When `review triage` or `review watch` returns `fixes_approved`, apply only the findings approved in the Fix Queue, push Revision `N+1` with `krakozhia review push --review <id> --step-summary "..." --fixed <id1,id2>`, and repeat until `approved` or `archived`.
5. **Approve and merge:** When a review reaches `approved` (excluding `release-please`, `roadrunner-gh-app`, and release PRs), treat that approval as explicit merge approval for the PR. Verify `revision.head_sha` matches PR `HEAD`. Mark the draft PR ready (`gh pr ready <N>`) and watch CI until all checks pass (`gh pr checks <N> --watch`). If a check fails from a runner or infrastructure problem, rerun only the failed jobs (`gh run rerun <run-id> --failed`) and continue watching. If a check fails from a branch defect, stop and fix it. Once checks are green, merge with `gh pr merge <N> --merge --delete-branch --subject "<PR title>"` and verify that local and remote branches are deleted.

## Triage Verification Rules

- Treat every reviewer finding as an unverified claim, not an automatic fix order. Never confirm a finding without checking the code first.
- Inspect the real file, callers, tests, and invariants before you set `confirmed` or `dismissed`.
- Verify third-party crate or stdlib runtime premises against pinned source or a real test before confirming a finding.
- Set `confirmed` only for reproducible defects on real code paths or concrete violations of project rules, security boundaries, or specs. State the real trigger and fix scope in `main_agent_note`.
- Set `dismissed` for false positives, misread code, already-guarded paths, speculative edge cases, test-helper-only inputs absent from the repository, YAGNI suggestions, out-of-scope refactors, and cosmetic nits. Cite exact `file:line` evidence in `main_agent_note`.
- **Untouched-file anchor rule:** When a finding reports a broken untouched file, anchor it on the causing diff line inside `repo/<path>` (`anchor_verified = true`) and cite the broken untouched `file:line` in `references[]`. Do not dismiss a valid untouched-file regression anchored on its causing diff line.
- Set `duplicate_of_id` when two or more findings share one root cause.
- Wait for `fixes_approved` and apply only the findings that the human approved in the Fix Queue.

## Other Commands

- **Build, install, and test:** Run `make build-push` to build `linux/amd64` Fedora 45 images on BuildKit (`wodka`) and push `server` and `worker` to `registry.lab.rustatian.me/krakozhia`. Run `make install` to install `krakozhia` and `ktui`, `make sync-skills` to upload `skills/bundle.tar.zst`, `make test` to run workspace checks and `kb/hooks` tests, and `ktui [review_id]` to open reviews inside Rex (`OSC 7501`, `OSC 7577`).
- **Inspect, watch, or delete reviews:** `krakozhia review watch <id> [--timeout DUR] [--ignore-approved]`, `krakozhia review list [--project P] [--status S] [-k N] [--json]`, and `krakozhia review delete <id>` (terminates `ReviewWorkflow` and deletes `reviews/<id>/` in RustFS).
- **Review skills bundle:** `krakozhia skills upload [--manifest kb/review-skills.json] [--dry-run] [--json]` validates frontmatter, merges overlays into `SKILL.md`, and uploads `skills/bundle.tar.zst`. Workers refresh the cached bundle automatically by RustFS ETag.
- **Knowledge Base (8 MCP tools):** MCP exposes `kb_list_projects`, `kb_upsert_project`, `kb_save_doc`, `kb_get_doc`, `kb_list_docs`, `kb_search`, `kb_record_benchmark`, and `kb_query_benchmarks`. Hybrid search uses `gemini-embedding-2` (1536-dim `pgvector` HNSW), `tsvector` FTS, and `pg_trgm` fallback with RRF fusion. Keep `AGENTS.md`, rules, learnings, and skills in `kb/` rather than storing them as KB documents.
- **Reviewer workers:** `krakozhia-worker` runs as a standalone binary in Kubernetes pods (`--temporal-address ADDR --temporal-namespace NS --task-queue krakozhia-review-worker --concurrency 1 --work-root /work`, with optional `--cli-bin`, `--cli-mode`, `--cli-arg`, and `--auth-rel-path`). Workers cache `skills/bundle.tar.zst` by ETag, run with `cwd = repo/`, default to `gemini-4-neon-high` (`high` effort), return outcomes inline through Temporal, strip `KRAKOZHIA_S3_*` and `AWS_*` from child CLI environments, and receive no database DSN, API token, or GitHub token.
