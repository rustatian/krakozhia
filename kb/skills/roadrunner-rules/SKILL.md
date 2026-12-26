---
name: roadrunner-rules
description: Release milestones, changelog formatting, Go test workspace, and AWS Lambda isolation rules for RoadRunner repositories. Use when working in roadrunner-server repositories.
---

# RoadRunner Rules

- For every RoadRunner release including patch releases, create a matching milestone on `roadrunner-server/roadrunner`, assign all closed issues and fix PRs to it, verify GitHub fields (assignee, labels, type, milestone, and project status), and close the milestone after publication.
- RoadRunner tracks all issues in `roadrunner-server/roadrunner`. When a PR in any `roadrunner-server` repository solves an issue, use `Closes roadrunner-server/roadrunner#<N>` or `Fixes roadrunner-server/roadrunner#<N>` in the PR body so merge closes the issue.
- When triaging, starting, or closing an issue in `roadrunner-server/roadrunner`, fill every applicable sidebar field:
  - `Assignees` (`rustatian`) and `Milestone` (`vX.Y.Z`, matching the target release).
  - `Labels`: category (`C-*` or `bug`), plugin/area (`P-*`, `D-driver`, or `A-*`), and priority (`Y-*`) when applicable.
  - `Type` and pinned custom `Fields -> Priority` via GraphQL `updateIssue(input: {id: "<issue-node-id>", issueTypeId: "<type-id>", issueFieldUpdates: [{fieldName: "Priority", operation: SET, value: "<Urgent|High|Medium|Low>"}]})`. Org `issueTypes` IDs: `Feature` (`IT_kwDOBXFWjc4A7-4H`), `Bug` (`IT_kwDOBXFWjc4A7-4E`), `Task` (`IT_kwDOBXFWjc4A7-4B`).
  - `Projects`: add to Project `#4` (`Jira 😄`, `PVT_kwDOBXFWjc4AVFOf`) via `gh project item-add 4 --owner roadrunner-server --url <issue-url>`, then set `Status` (`PVTSSF_lADOBXFWjc4AVFOfzgNeIlc`: `🏗 In progress` `eef95a05`, `👀 In review` `95239c0e`, `✅ Done` `52e96cd1`), `Priority` (`PVTSSF_lADOBXFWjc4AVFOfzgNeInM`: `🌋 Urgent` `d1721f87`, `🏔 High` `5ff3dd07`, `🏕 Medium` `ce632ff9`, `🏝 Low` `6a5174cb`), and `Size` (`PVTSSF_lADOBXFWjc4AVFOfzgNeInQ`: `🐋 X-Large` `9595289c`, `🦑 Large` `bc87f4ea`, `🐂 Medium` `16a93558`, `🐇 Small` `3040ccc9`, `🦔 Tiny` `d8dffad4`) with `gh project item-edit`.
- During releases, align plugin dependencies and Go/PHP versions, and coordinate version bumps across `roadrunner-server`, docs, and `velox`. Before merging any `release-please` PR, rewrite `CHANGELOG.md` and the PR body in STE while preserving `---` delimiters and `## X.Y.Z` headings. Only the `roadrunner-server/docs` release-notes PR may be auto-merged during the release flow; all other docs PRs require explicit approval.
- Maintain plugin tests in a separate Go workspace entry with its own `go.mod` to isolate them from the main plugin module. Run isolated root-module tests with `env GOWORK=off go test ...` so `go.work.sum` stays clean; when updating dependencies across both modules, run `go get -u all && go mod tidy` in root and `tests/`, then run `go work sync`.
- Keep the `aws-lambda` adapter free of direct or transitive dependencies on the RoadRunner HTTP plugin. Copy small required HTTP helpers locally instead of adding a shared module. Verify with `env GOWORK=off go list -mod=readonly -m all`.
