---
name: docs-and-pr-rules
description: Static review rules for documentation formatting, comments, SVG diagrams, CI job containers, local GitHub actions checkout, and shell scripts. Use when reviewing docs, SVGs, CI workflows, Makefiles, or shell scripts.
---

# Documentation, CI, and Shell Review Rules

- Flag hard-wrapped prose in documentation: keep one paragraph on one line and one bullet on one line.
- Flag documentation code samples cluttered with micro-optimizations or boilerplate recovery; performance notes belong outside code blocks.
- Prefer positive technical comment constraints (avoid "deliberately not X" or "instead of Y") and flag missing documentation links for non-obvious constraints.
- Flag conditional future phrasing in product documentation (such as "Once vX.Y is released" or "plans to add") unless the file is explicitly an announcement or roadmap.
- When endpoints, workers, tables, or architectural components change, check whether README SVG architecture diagrams and README text are updated in the same change.
- Flag CI job containers that omit `--init`, because PID 1 should reap orphaned worker processes instead of leaving zombies.
- In GitHub Actions jobs that call a local action (`uses: ./.github/actions/<name>`), verify that the last preceding workspace-root `actions/checkout` (omitted `path`, `.`, or `./`) omits `ref` and `repository` overrides and includes `.github/actions/<name>` when `sparse-checkout` is set.
- In shell scripts and inline CI steps, flag assignments to `status` because `status` is read-only in `zsh`; use `rc=$?` instead.
- Verify documented commands, flags, and paths directly against the repository source code and CI workflows.
