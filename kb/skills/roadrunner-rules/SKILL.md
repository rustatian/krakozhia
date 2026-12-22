---
name: roadrunner-rules
description: Release milestones, changelog formatting, Go test workspace, and AWS Lambda isolation rules for RoadRunner repositories. Use when working in roadrunner-server repositories.
---

# RoadRunner Rules

- For every RoadRunner release including patch releases, create a matching milestone on `roadrunner-server/roadrunner`, assign all closed issues and fix PRs to it, verify GitHub fields (assignee, labels, type, milestone, and project status), and close the milestone after publication.
- During releases, align plugin dependencies and Go/PHP versions, and coordinate version bumps across `roadrunner-server`, docs, and `velox`. Before merging any `release-please` PR, rewrite `CHANGELOG.md` and the PR body in STE while preserving `---` delimiters and `## X.Y.Z` headings. Only the `roadrunner-server/docs` release-notes PR may be auto-merged during the release flow; all other docs PRs require explicit approval.
- Maintain plugin tests in a separate Go workspace entry with its own `go.mod` to isolate them from the main plugin module.
- Keep the `aws-lambda` adapter free of direct or transitive dependencies on the RoadRunner HTTP plugin. Copy small required HTTP helpers locally instead of adding a shared module. Verify with `env GOWORK=off go list -mod=readonly -m all`.
