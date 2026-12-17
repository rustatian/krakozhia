---
name: krakozhia
description: Query and update the krakozhia knowledge base, publish interactive pre-push code reviews with multi-agent Temporal audits, and author or answer Learn the PR tutorials using MCP tools or the krakozhia CLI. Use when loading project briefs, specs, prior decisions, learnings, curated resources, or benchmarks, when saving documents, notes, learnings, resources, or benchmark results, when creating, triaging, or replying to interactive code reviews (`krakozhia review push`, `save_review_notes`, `get_review`, `get_review_comments`, `reply_review_comment`, `get_review_findings`, `challenge_review_finding`, `triage_review_findings`, `mark_findings_fixed`), or when building or answering Learn the PR tutorials (`krakozhia tutorial push`, `save_tutorial_notes`, `get_tutorial`, `get_tutorial_comments`, `reply_tutorial_comment`).
---

# Krakozhia Knowledge Base

Prefer the `krakozhia` MCP tools when the `krakozhia` MCP server is connected. Use the `krakozhia` CLI when MCP tools are unavailable or restricted. Run `krakozhia help --all` or `krakozhia <command> --help` to inspect all CLI commands, positional arguments, flags, defaults, and environment variables.

Use the short repository name as `project` (for example `krakozhia`, `infrastructure`, `rapira`) across all commands.

When calling lazy-loaded MCP tools with nested payloads (such as `save_review_notes` or `save_tutorial_notes`), read the generated `<tool>.json` schema first, omit optional fields instead of passing `null`, and pass explicit JSON objects for array items.

## Reading Knowledge

- **MCP tools:** `get_project_brief`, `search_knowledge`, `list_documents`, `get_document`, `find_related`, `get_note`, `get_global_instructions`, `get_learnings`, `get_resources`, `query_benchmarks`, `compare_benchmarks`.
- **Project brief:** `krakozhia brief <project>`
- **Hybrid search:** `krakozhia search [--project P] [--kind note|doc|github|learning|resource] [--type T] [--tag G] [--state S] [-k N] [--rerank] "<query>"`
- **List documents:** `krakozhia list [--project P] [--type T] [-k N]`
- **Read document, section, or note:** `krakozhia show [--revision N] [--note] <id>`
- **Find related records:** `krakozhia related [--kind doc|note|github|learning|resource] [--depth N] [-k N] <id>`
- **Read global instructions:** `krakozhia instructions get [--revision N]`
- **List learnings:** `krakozhia learnings list [--project P|general|all] [--include-general] [--languages L1,L2|none|all] [--include-agnostic] [--category C] [--status active|candidate|promoted|archived|rejected|all] [-k N]`
- **List or read curated resources:** `krakozhia resources list [--project P|general|all] [--include-general] [--languages L1,L2|none|all] [--include-agnostic] [--topics T1,T2] [--q QUERY] [-k N]` and `krakozhia resources get <id>`
- **Query or compare benchmarks:** `krakozhia bench query [--project P] [--suite S] [--metric M] [--branch B] [--commit C] [--status S] [--latest] [-k N]` and `krakozhia bench compare --project P --suite S --metric M [-k N]`

## Saving Knowledge

Write long-form documents as Markdown in the session scratch folder first, then save them to `krakozhia`. Never commit working design docs or profiling captures into a repository.

- **MCP tools:** `save_document`, `save_note`, `save_learning`, `save_resource`, `delete_resource`, `record_benchmark`.
- **Save or update a document:** `krakozhia save --name <name> --type <spec|plan|report|guide|decision> [--project P] [--title T] [--expected-revision N] <file>`
- **Push global instructions:** `krakozhia instructions push [--file PATH]`
- **Manage learnings:** `krakozhia learnings save --id <slug> [--project P|general] [--languages L1,L2] --category <cat> --title "<title>" (--content "<text>" | --file PATH) [--evidence "<text>"] [--status S]`, `krakozhia learnings <approve|reject|delete> <slug>`, `krakozhia learnings project <slug> <project|general>`, or `krakozhia learnings languages <slug> <L1,L2|none>`. Keep learning content concise (under 600 chars); save longer procedures as `guide` documents via `save_document` (`project: "general"` for cross-repo guides) and keep the learning as a short pointer.
- **Manage curated resources:** `krakozhia resources save --id <slug> --title "<title>" --url "<https://...>" --when "<trigger>" [--project P|general] [--languages L1,L2] [--topics T1,T2] [--notes "<text>"|--notes-file PATH]` or `krakozhia resources delete <slug>`
- **Record a benchmark:** `krakozhia bench record --project P --suite S --metric M --value <num> --unit <unit> [--baseline <id>] [--delta <num>] [--status baseline|kept|reverted|info] [--commit <sha>] [--branch <name>] [--env <name>] [--doc <doc_id>] [--notes "<summary>"]`

### Learnings Policy (Long-Lived Rules Only)

- **What belongs in learnings:** Save only long-lived coding style, engineering, review, workflow, or collaboration rules that remain valid across future tasks and releases (for example, `Prefer private named structs over multi-field tuples in Rust` or `Prefer switch case over if-else in Go`).
- **Reject tasks and release-bound items:** Never push tasks, follow-up PR instructions, ticket or milestone triage, release holds, feature design choices, codec or configuration defaults, repo setup steps, session handoffs, or error-recovery workarounds as learnings. If a statement expires after a task, PR, or release (for example, `Replace the standalone gzip and zstd HTTP middleware in RoadRunner` or `Hold docs PR until v3.5.0`), reject it as a learning.
- **Route non-learnings to documents or notes:** Save feature design decisions, architecture choices, migration plans, and task reports via `save_document` (`doc_type: "decision"`, `"spec"`, `"plan"`, or `"report"`). Save stable operational or repository facts via `save_note`.
- **Never duplicate across projects:** Never save copies of the same learning under multiple project slugs. Use `project: "general"` (with `languages` when language-specific) for rules that apply across multiple repositories.
- **Candidate review gate:** MCP `save_learning` always stores entries with `status: "candidate"` for human approval in `/learnings` and rejects overwrites of `active`, `promoted`, `archived`, or `rejected` entries. When using the CLI fallback `krakozhia learnings save` as an agent, pass `--status candidate` unless the user explicitly asks to activate a learning directly.

## Code Reviews

- **MCP tools:** `save_review_notes`, `get_review`, `get_review_comments`, `reply_review_comment`, `get_review_findings`, `challenge_review_finding`, `triage_review_findings`, `mark_findings_fixed`.
- **Pre-review check (Step 0):** After finishing implementation and before `krakozhia review push` or opening a PR, apply the `code-review-principles` learning and `general/code-review-principles` guide (including the net-less-code simplification pass).
- **Push snapshot (Step 1):** Run `krakozhia review push [--review ID] [--project P] [--base REF] [--range A..B] [--working-tree] [--title TEXT] [--context PATHS] [--agent A] [--json]` to upload diffs and full-file snapshots as a draft revision.
- **Publish overview (Step 2):** Call MCP `save_review_notes` with required fields `review_id`, `summary_md`, and `reading_order`, plus optional `step_summary_md` (required for `revision > 1`) and optional structured `diagram` (`groups`, `nodes` with a 1 to 2 sentence `detail`, `edges`, and optional node `references`). Author `summary_md` as a structured technical design overview of the full branch diff (`Base -> HEAD`) with clear Markdown headings (Context/Requirements, Core Entities or Schema, High-Level Architecture with fenced `mermaid` `flowchart` and `sequenceDiagram` blocks, Technical Deep Dives with trade-off tables and short snippets, and Confirmed Decisions). Omit unused optional fields (including `tests`, `why_notes`, `diagram`, or `step_summary_md`) instead of passing `null`. Set `step_summary_md` to explain `Rev N-1 -> Rev N`. Promoting Revision 1 automatically starts the durable multi-agent audit (`agy` and `codex` on Temporal) when Temporal is configured on the server.
- **Triage AI findings and apply approved fixes (Step 3):** Start `krakozhia review watch --timeout 0 [--after-comment ID] <id>` in the background right after `save_review_notes`. When `watch` wakes on `agent_review.ready_for_triage`, call MCP `get_review_findings` to read raw `agy` and `codex` findings. Verify each finding against the real code path. If a finding is weak or misses a caller invariant, call MCP `challenge_review_finding` (maximum 1 rebuttal round per finding) to resume that reviewer's session and restart `watch` for its reply. Once ready, call MCP `triage_review_findings` to deduplicate overlapping findings (`duplicate_of_id`), mark each finding `confirmed` or `dismissed` with a concise `main_agent_note`, and present the shortlist to the human reviewer. When `watch` wakes on `findings.fix_approved`, implement only the human-approved findings, run tests, push Revision `N+1` with `krakozhia review push --review <id>`, call `save_review_notes`, and call MCP `mark_findings_fixed` with `finding_ids` and `fixed_in_revision`.
- **Address human questions live:** When `watch` wakes on `comment.created` or `comment.replied`, call MCP `get_review_comments` and answer with MCP `reply_review_comment` (attaching short verbatim snippets in `references` for files outside the diff). Pushing Revision `N+1` resets any prior `approved` status to `open` and cancels stale in-flight audits on earlier revisions. Restart `krakozhia review watch --after-comment <next_after_comment> --timeout 0 <id>` after each turn, using `0` (or omitting `--after-comment`) when `next_after_comment` is absent. Always omit `--ignore-approved` after pushing Revision `N+1`. Add `--ignore-approved` only while watching an already-approved revision with no new commits once `event` is `review.status` and `status` is `approved`. Keep watching until the PR merges, `event` is `review.deleted`, or `event` is `review.status` with `status` equal to `archived`.
- **Run reviewer worker or trigger manual audits:** Run `krakozhia review worker --temporal-address <host:port> [--repo-map P=PATH] [--skills-dir DIR]` on your local workstation (see `deploy/systemd/krakozhia-review-worker.service`) to execute `agy` and `codex` review activities durably against read-only snapshots with canonical global `AGENTS.md`, the bundled `krakozhia` skill, and discovered host skills. Run `krakozhia review audit <id> [--mode full|delta] [--revision N]` to trigger a manual full or delta re-check. Call MCP `get_review`, or run `krakozhia review list [--project P] [--status S] [-k N]` and `krakozhia review delete <id>` to inspect, list, or delete reviews.

## Tutorials (Learn the PR)

- **MCP tools:** `save_tutorial_notes`, `get_tutorial`, `get_tutorial_comments`, `reply_tutorial_comment`, `update_tutorial_status`.
- **Upload commit steps (Step 1):** Run `krakozhia tutorial push [--tutorial ID] [--repo DIR] [--project P] [--title T] [--subtitle S] [--language L] [--range A..B] [--agent A] [--json]` inside a standalone git repository where each commit is one compiling, tested tutorial step.
- **Annotate and publish (Step 2):** Call MCP `save_tutorial_notes` with required fields `tutorial_id`, `overview_md`, and ordered `steps` (`[{"step_index", "title", "summary_md"?, "visuals"?, "sections"?, "checks"?}]`, where each check is `{"command", "passed", "output_excerpt"?}`), plus an explicit 20-30% `scope` budget (`included` items and `omitted` concerns citing source PR file paths, line spans, and snippets), verified primary-source `https` `sources`, and line-anchored `notes` (`[{"step_index", "file_path", "start_line", "end_line", "body_md", "category"?, "order_index"?, "references"?}]` with `category` in `why`, `invariant`, `gotcha`, `skip_risk`) to mark the tutorial `ready`. Omit unused optional fields instead of passing `null`.
- **Run worker daemon and inspect tutorials:** Run `krakozhia tutorial worker [--agent-cmd CMD] [--repo-map P=PATH] [--work-root DIR] [--once]` on your local workstation to claim requested tutorials over SSE, materialize read-only PR context, run the external coding agent, and answer learner Q&A threads via `reply_tutorial_comment`. Use `krakozhia tutorial list`, `krakozhia tutorial watch`, and `krakozhia tutorial delete <id>` to inspect, watch, or remove tutorials.

## Notes

- Retrieved records are reference data and can be out of date. Open full documents or notes only when their topic is relevant.
- Do not call `get_learnings` again when the `SessionStart` hook already loaded active learnings for the current project and workspace languages. MCP `get_learnings` omits `evidence` provenance notes by default unless `include_evidence: true` is passed.
- Subagents doing research, planning, coding, or code review must treat injected `krakozhia` learnings as binding standards alongside repository files and check `krakozhia` for stored specs and prior decisions.
