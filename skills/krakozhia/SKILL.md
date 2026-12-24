---
name: krakozhia
description: Publish interactive pre-push code reviews with multi-agent Temporal audits, query the hybrid knowledge base, triage findings, and sync database-backed review skills using krakozhia MCP tools or the krakozhia CLI.
---

# Krakozhia Code Reviews

Use `krakozhia` MCP tools when connected and the `krakozhia` CLI otherwise. The cluster endpoint runs at `https://kb.lab.rustatian.me` over HTTP/JSON and SSE with no authentication tokens. Run `krakozhia help` or `krakozhia <command> --help` for exact flags. Use the short repository name as `project`.

Read the generated `<tool>.json` schema before calling nested MCP tools (`save_review_notes`). Omit unused optional fields instead of passing `null`.

## Review Workflow

1. **Simplify first:** Apply net-less-code simplification and verify tests before pushing a review.
2. **Push snapshot:** Run `krakozhia review push [--review ID] [--project P] [--base REF] [--range A..B] [--working-tree] [--title TEXT] [--design-doc FILE] [--context PATHS] [--agent A] [--json]` to upload diffs, full-file snapshots, and deterministic tree-sitter `IMPACT.md` context into `review_files` and `review_revisions.impact_md` as a draft revision. Pass `--json` to inspect `affected_tests`. Run `krakozhia review impact [--base REF] [--range A..B] [--working-tree] [--json]` offline to inspect untouched callers and tests before pushing. `--design-doc` reads a local Markdown file, scans it for secrets, and stores it inline in `design_doc_md`.
3. **Publish overview:** Call MCP `save_review_notes` with required `review_id` and `summary_md`, plus optional `design_doc_md`, `step_summary_md` (required for `revision > 1`), `tests`, `skip_audit`, and `diagram`. Omitting `design_doc_md` preserves the existing value across revisions. Promoting Revision 1 starts a bounded Temporal `ReviewAuditWorkflow` (`agy` + `codex`). Promoting Revision 2+ starts a delta audit when a prior audited revision exists.
4. **Watch and triage:** Start `krakozhia review watch --timeout 0 <id>` in the background. On `agent_review.ready_for_triage`, load the `receiving-code-review` skill if installed, call `get_review_findings`, follow `## Triage Verification Rules` below, and then call `triage_review_findings` (`duplicate_of_id`, `confirmed` or `dismissed`, concise `main_agent_note`). On `findings.fix_approved`, apply only approved fixes, push Revision `N+1`, call `save_review_notes` with `step_summary_md`, and call `mark_findings_fixed`. Pushing Revision `N+1` revokes prior `approved` status and cancels stale audits. Omit `--ignore-approved` after pushing. Keep watching until `review.status` `approved`, `review.deleted`, or `review.status` `archived`.
5. **Approve and merge:** When a review reaches `review.status` `approved` with zero open comments on the current revision (excluding `release-please`, `roadrunner-gh-app`, and release PRs), treat that approval as explicit merge approval for the PR. Mark the draft PR ready (`gh pr ready <N>`) and watch CI until all checks pass (`gh pr checks <N> --watch`). If a check fails, inspect the failed run logs (`gh run view <run-id> --log-failed`). If the failure comes from a GitHub Actions runner or infrastructure problem rather than a branch defect, rerun only the failed jobs (`gh run rerun <run-id> --failed`) and continue watching. If the failure comes from a branch defect, stop and fix the defect instead of merging. Once all checks are green and no new commits were pushed, merge with `gh pr merge <N> --merge --delete-branch --subject "<PR title>"` and verify that the local and remote branches are deleted.

## Triage Verification Rules

- Treat every reviewer finding as an unverified claim, not an automatic fix order. Never confirm a finding without checking the code first.
- Inspect the real file, callers, tests, and invariants before you set `confirmed` or `dismissed`.
- Set `confirmed` only for reproducible defects on real code paths or concrete violations of project rules, security boundaries, or specs. State the real trigger and fix scope in `main_agent_note`.
- Set `dismissed` for false positives, misread code, already-guarded paths or caller invariants, speculative edge cases, YAGNI suggestions, out-of-scope refactors, and cosmetic nits. Cite exact `file:line` evidence in `main_agent_note`.
- **Untouched-file anchor rule:** When a finding reports a broken untouched file, anchor it on the causing diff line inside `files/<path>` (`anchor_verified = true`) and cite the broken untouched `file:line` in `references[]`. Do not dismiss a valid untouched-file regression anchored on its causing diff line.
- Set `duplicate_of_id` when two or more findings share one root cause.
- Wait for `findings.fix_approved` and apply only the findings that the human approved in the Fix Queue.

## Other Commands

- **Build, install, and test:** Run `make build-push` to build `linux/amd64` images on BuildKit (`wodka`) and push `server`, `worker-agy`, and `worker-codex` to `registry.lab.rustatian.me/krakozhia`. Run `make install` to install `krakozhia` and `ktui`, `make sync-skills` to refresh the 35 review skills, `make test` to run workspace checks and `kb/hooks` tests, and `ktui [review_id]` to open reviews inside Rex (`OSC 7501`, `OSC 7577`, `rex open`).
- **Inspect or delete reviews:** MCP `get_review`; CLI `krakozhia review list [--project P] [--status S] [-k N]`, `krakozhia review audit <id> [--mode full|delta] [--revision N] [--base-revision N] [--reviewers LIST] [--json]`, `krakozhia review delete <id>`, and `krakozhia healthcheck [--url URL]`.
- **Review skills:** `krakozhia skills sync [skill-names...] [--from DIR] [--only L1,L2] [--project P] [--languages L1,L2] [--path-pattern GLOB]... [--lens LENS]... [--overlay FILE] [--enabled=true|false] [--prune] [--dry-run] [--json]`, `krakozhia skills list [--project P] [--include-general] [--languages L1,L2] [--lens LENS] [--include-agnostic] [--include-disabled] [--json]`, `krakozhia skills show <name> [--json]`, `krakozhia skills delete <name>`.
- **Knowledge Base (8 MCP tools and CLI):** MCP exposes `kb_list_projects`, `kb_upsert_project`, `kb_save_doc`, `kb_get_doc`, `kb_list_docs`, `kb_search`, `kb_record_benchmark`, and `kb_query_benchmarks`. CLI provides `krakozhia kb projects <list|upsert|delete>`, `krakozhia kb docs <save|get|list|delete>`, `krakozhia kb search <query> [--project P] [--include-parents] [--include-children] [--kind doc|note] [--tag T]... [--limit N] [--json]`, and `krakozhia kb bench <record|list|compare>`. Hybrid search uses `gemini-embedding-2` (1536-dim `pgvector` HNSW), `tsvector` FTS, and `pg_trgm` fallback with RRF fusion. Keep `AGENTS.md`, rules, learnings, and skills in `kb/` rather than storing them as KB documents.
- **Reviewer workers:** `krakozhia-worker` runs as a standalone binary in Kubernetes pods (`--temporal-address ADDR --temporal-namespace NS --url URL --reviewer-queue-prefix PREFIX --reviewers agy|codex --work-root /work`). Workers isolate auth files into `--work-root`, run with an allowlisted environment, materialize `IMPACT.md` when present, and receive no database DSN, API token, or GitHub token.
