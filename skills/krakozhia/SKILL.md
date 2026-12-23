---
name: krakozhia
description: Publish interactive pre-push code reviews with multi-agent Temporal audits, triage findings, reply to review comments, and sync database-backed review skills using krakozhia MCP tools or the krakozhia CLI.
---

# Krakozhia Code Reviews

Use `krakozhia` MCP tools when connected and the `krakozhia` CLI otherwise. Local Compose endpoints run on `http://127.0.0.1:8080` and `grpc://127.0.0.1:9090` with no authentication. Run `krakozhia help --all` or `krakozhia <command> --help` for exact flags. Use the short repository name as `project`.

Read the generated `<tool>.json` schema before calling nested MCP tools (`save_review_notes`). Omit unused optional fields instead of passing `null`.

## Review Workflow

1. **Simplify first:** Apply net-less-code simplification and verify tests before pushing a review.
2. **Push snapshot:** Run `krakozhia review push [--review ID] [--project P] [--base REF] [--range A..B] [--working-tree] [--title TEXT] [--design-doc FILE] [--context PATHS] [--agent A] [--json]` to upload diffs and full-file snapshots as a draft revision. `--design-doc` reads a local Markdown file, scans it for secrets, and stores it inline in `design_doc_md`.
3. **Publish overview:** Call MCP `save_review_notes` with required `review_id`, `summary_md`, and `reading_order`, plus optional `design_doc_md`, `step_summary_md` (required for `revision > 1`), `tests`, `skip_audit`, and `diagram`. Omitting `design_doc_md` preserves the existing value across revisions. Promoting Revision 1 starts a full Temporal multi-agent audit (`agy` + `codex`); promoting Revision 2+ starts a delta audit when a prior audited revision exists.
4. **Watch and triage:** Start `krakozhia review watch --timeout 0 [--after-comment ID] <id>` in the background. On `agent_review.ready_for_triage`, load the `receiving-code-review` skill if installed, call `get_review_findings`, follow `## Triage Verification Rules` below, optionally rebut weak `critical` or `high` findings with `challenge_review_finding` (max 1 round), then call `triage_review_findings` (`duplicate_of_id`, `confirmed` or `dismissed`, concise `main_agent_note`). On `findings.fix_approved`, apply only approved fixes, push Revision `N+1`, call `save_review_notes`, and call `mark_findings_fixed`.
5. **Answer questions:** On `comment.created` or `comment.replied`, call `get_review_comments` and answer with `reply_review_comment`. Pushing Revision `N+1` revokes prior `approved` status and cancels stale audits; omit `--ignore-approved` after pushing. Keep watching until merge, `review.deleted`, or `review.status` `archived`.

## Triage Verification Rules

- Treat every reviewer finding as an unverified claim, not an automatic fix order. Never confirm a finding without checking the code first.
- Inspect the real file, callers, tests, and invariants before you set `confirmed` or `dismissed`.
- Set `confirmed` only for reproducible defects on real code paths or concrete violations of project rules, security boundaries, or specs. State the real trigger and fix scope in `main_agent_note`.
- Set `dismissed` for false positives, misread code, already-guarded paths or caller invariants, speculative edge cases, YAGNI suggestions, out-of-scope refactors, and cosmetic nits. Cite exact `file:line` evidence in `main_agent_note`.
- Set `duplicate_of_id` when two or more findings share one root cause.
- Call `challenge_review_finding` (max 1 round per finding) before dismissing a questionable `critical` or `high` finding when the reviewer missed an invariant.
- Wait for `findings.fix_approved` and apply only the findings that the human approved in the Fix Queue.

## Other Commands

- **Local stack and TUI:** Run `make deploy` to start Docker Compose (PostgreSQL 19, Temporal, `krakozhia`), install `krakozhia`, sync 35 skills, and install `krakozhia-tui`. Run `make redeploy` after server or TUI changes, `make sync-skills` to refresh skills, `make workers` to start isolated native `agy` and `codex` workers, and `make tui` (or `krakozhia-tui [review_id]`) to open reviews inside Rex (`OSC 7501`, `OSC 7577`, `rex open`).
- **Inspect or delete reviews:** MCP `get_review`; CLI `krakozhia review list [--project P] [--status S] [-k N]`, `krakozhia review audit <id> [--mode full|delta] [--revision N]`, `krakozhia review delete <id>`.
- **Review skills:** `krakozhia skills sync [skill-names...] [--from DIR] [--only L1,L2] [--project P] [--languages L1,L2] [--path-pattern GLOB]... [--lens LENS]... [--overlay FILE] [--enabled=true|false] [--prune] [--dry-run] [--json]`, `krakozhia skills list`, `krakozhia skills show <name>`, `krakozhia skills delete <name>`.
- **Run reviewer worker:** `krakozhia review worker --temporal-address 127.0.0.1:7233 --workflow-worker=false --reviewers agy,codex [--repo-root DIR]... [--repo-map P=PATH]... [--work-root DIR] [--skills-dir DIR]`. Isolated workers symlink only required host auth files into `--work-root` and pass `--ignore-user-config` and `--ignore-rules` to `codex`.
