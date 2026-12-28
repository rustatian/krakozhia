---
name: docs-and-pr-rules
description: Documentation formatting, commenting, verification, SVG alignment, GitHub PR/issue hygiene, CI container, and shell scripting rules. Use when writing docs, comments, PRs, CI workflows, or shell scripts.
---

# Documentation, PR, CI, and Shell Rules

- Never hard-wrap prose in documentation or PR descriptions: keep one paragraph on one line and one bullet on one line.
- Do not use em-dashes or en-dashes; use a hyphen (`-`) or a colon (`:`).
- Keep documentation code samples focused on clear API usage without micro-optimizations or boilerplate recovery; place performance notes outside code blocks.
- State technical comment constraints positively (avoid "deliberately not X" or "instead of Y") and append verified documentation links for non-obvious terms.
- Write articles and docs in present tense as if already released unless asked for announcement wording. Avoid conditional phrasing such as "Once vX.Y is released" or "plans to add".
- Review English content and get approval before translating into other languages on multi-locale sites.
- Verify every documented command, flag, code sample, and container workflow by running it in an isolated disposable container or scratch directory before opening or merging docs.
- On every PR, check whether README SVG architecture diagrams need updates. Update diagrams and README text in the same PR when endpoints, workers, tables, or architectural components change.
- Use repo/org templates for issues and PRs instead of duplicating metadata or LOC estimates in the body. When creating, updating, or closing a PR or issue, fill every applicable sidebar field: `Assignees` (`rustatian`, without `@` in `gh` flags), `Labels`, `Type`, custom `Fields` (such as `Priority`), `Projects` (`Status` set to `In review` on open PRs and `Done` after merge, plus `Priority` and `Size`), `Milestone`, and `Development` links. Pass PR and issue bodies via `--body-file` (using a temporary `/tmp` file deleted afterward) instead of inline double-quoted strings with backticks. Track small PR slices as a Markdown checklist in one parent issue, and mark completed checkboxes after merge.
- Keep PR bodies as short, single-line STE bullets scoped strictly to the PR.
- Validate automated and bot review comments against real code paths: skip speculative suggestions, resolve bot threads without replying, and treat zero-comment quota notices as non-blocking.
- When consolidating multiple Dependabot PRs into one target PR, merge `origin/master` and each included Dependabot branch with `git merge --no-ff --no-commit <ref> && git commit -s -S -m "..."` so merge commits stay signed and GitHub marks the consolidated PRs as merged on merge; close any skipped Dependabot PRs with `gh pr close <N> --delete-branch` without posting a comment.
- Run CI job containers with `--init` so PID 1 reaps orphaned worker processes instead of leaving zombies.
- In GitHub Actions jobs that call a local action (`uses: ./.github/actions/<name>`), ensure the last preceding workspace-root `actions/checkout` (omitted `path`, `.`, or `./`) omits `ref` and `repository` overrides and includes `.github/actions/<name>` when `sparse-checkout` is set.
- Never assign to `status` in shell commands (`status` is read-only in `zsh`); use `rc=$?` instead.
