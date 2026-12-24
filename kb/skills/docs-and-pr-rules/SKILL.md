---
name: docs-and-pr-rules
description: Documentation formatting, commenting, verification, SVG alignment, GitHub PR/issue hygiene, CI container, and shell scripting rules. Use when writing docs, comments, PRs, CI workflows, or shell scripts.
---

# Documentation, PR, CI, and Shell Rules

- Never hard-wrap prose in documentation or PR descriptions: keep one paragraph on one line and one bullet on one line.
- Do not use em-dashes or en-dashes; use a hyphen (`-`) or a colon (`:`).
- Keep documentation code samples focused on clear API usage without micro-optimizations or boilerplate recovery; place performance notes outside code blocks.
- Write short, positive technical comments explaining what or why without restating the code. State constraints positively (avoid "deliberately not X" or "instead of Y"). Append verified documentation links for non-obvious terms.
- Write articles and docs in present tense as if already released unless asked for announcement wording. Avoid conditional phrasing such as "Once vX.Y is released" or "plans to add".
- Review English content and get approval before translating into other languages.
- Verify every documented command, flag, code sample, and container workflow by running it in an isolated disposable container or scratch directory before opening or merging docs.
- On every PR, check whether README SVG architecture diagrams need updates. Update diagrams and README text in the same PR when endpoints, workers, tables, or architectural components change.
- Use repo/org templates for issues and PRs instead of duplicating metadata or LOC estimates in the body. When creating, updating, or closing an issue, fill every applicable sidebar field: `Assignees` (`@rustatian`), `Labels`, `Type`, custom `Fields` (such as `Priority`), `Projects` (including `Status`, `Priority`, and `Size`), and `Milestone`. Track small PR slices as a Markdown checklist in one parent issue, and mark completed checkboxes after merge.
- Keep PR bodies as short, single-line STE bullets scoped strictly to the PR. Use official GitHub closing keywords (`Closes #<N>`, `Fixes #<N>`, or `Closes owner/repo#<N>` / `Fixes owner/repo#<N>` across repositories) when a PR solves an issue; never use `Addresses` or non-closing statuses.
- Validate automated and bot review comments (such as CodeRabbit) against real code paths: skip speculative suggestions, resolve bot threads without replying, and treat zero-comment quota notices as non-blocking.
- Run CI job containers with `--init` so PID 1 reaps orphaned worker processes instead of leaving zombies.
- Keep Bash, `sh`, and `Makefile` scripts simple without complex logic, rare features, or bashisms. Never assign to `status` in shell commands (`status` is read-only in `zsh`); use `rc=$?` instead.
