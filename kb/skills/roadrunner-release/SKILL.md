---
name: roadrunner-release
description: >-
  Use when preparing, auditing, curating, or publishing a RoadRunner release or
  plugin release across roadrunner-server repositories, roadrunner-server/docs,
  and roadrunner-server/velox, including release-please PR curation, GitHub
  milestones, and post-release verification.
---

# RoadRunner Release Runbook

Use this procedure to prepare, publish, and verify a RoadRunner minor or patch release across `roadrunner-server/roadrunner`, bundled plugins, `roadrunner-server/docs`, and `roadrunner-server/velox`.

**REQUIRED SUB-SKILL:** Read `roadrunner-rules` before starting.

## 1. Audit Release Scope and Milestone

1. Create milestone `vX.Y.Z` on `roadrunner-server/roadrunner` (required for patch releases as well as minor releases).
2. Inspect open issues, merged PRs, and open `release-please` PRs across `roadrunner`, shared libraries (`api-go`, `api-plugins`, `context`, `endure`, `errors`, `events`, `goridge`, `pool`, `priority_queue`, `tcplisten`), bundled plugins, `roadrunner-server/docs`, and `roadrunner-server/velox`.
3. Inspect upstream Go dependency changelogs for security patches and bug fixes before selecting version bumps.
4. Exclude archived or retired plugins: never release, update, or add `roadrunner-server/tcp` (archived), `gzip`, or `zstd` (replaced by `compression`).
5. Handle `temporalio/roadrunner-temporal` separately (external organization); check replay nondeterminism (`[TMPRL1100]`) before bumping or merging Temporal PRs.
6. Confirm the release scope, plugin list, and deferred items with the user before making mutations.

## 2. Release Libraries and Plugins in Dependency Order

1. Release in order: shared libraries (`api-go` first if changed) -> core hubs (`logger`, `server`, `rpc`, `jobs`, `status`, `kv`, `metrics`) -> leaf plugins and drivers.
2. Freeze unrelated merges to `master` while a `release-please` PR is open, because pushing to `master` triggers `release-please` to overwrite curated notes.
3. Check out `release-please--branches--master` (after `git fetch origin`), curate `CHANGELOG.md` (Section 3), commit with `git commit -s -S -m "docs: update the <repo> v<X.Y.Z> release notes"`, and push without `--force`.
4. Update the `release-please` PR body with `gh pr edit <N> --repo roadrunner-server/<repo> --body-file /tmp/<repo>-body.md` and remove `/tmp/<repo>-body.md`.
5. Verify CI check runs specifically against the **new** commit SHA before merging; never trust passing checks from the bot's earlier commit SHA:
   ```fish
   gh api repos/roadrunner-server/<repo>/commits/<NEW_SHA>/check-runs --jq '.check_runs[] | "\(.name): \(.status)/\(.conclusion)"'
   ```
6. If a `macos-latest` check ends with `conclusion: "cancelled"`, `runner_id: 0`, and empty `steps: []` on a `CHANGELOG.md`-only commit, do not re-run macOS PR jobs. Verify three facts and report them explicitly to the user:
   - The curation commit modifies only `CHANGELOG.md`.
   - The immediately preceding commit with identical code already passed macOS CI.
   - All Linux, durability, CodeQL, and linter checks passed on the new HEAD SHA.
7. Merge approved `release-please` PRs with `gh pr merge <N> --repo roadrunner-server/<repo> --merge --delete-branch --subject "<PR title>"`.
8. Watch the `release-please` workflow triggered by the merge and verify tag `v<X.Y.Z>` and the curated release body (`gh release view v<X.Y.Z> --repo roadrunner-server/<repo> --json tagName,body,publishedAt`) before updating `roadrunner`.

## 3. Curate `CHANGELOG.md` and `release-please` PR Bodies

1. Replace the auto-generated `## [X.Y.Z](...) (YYYY-MM-DD)` compare heading with `## X.Y.Z (YYYY-MM-DD)`. Keep `releases: [docs](https://docs.roadrunner.dev/docs/releases)` at the top of `roadrunner/CHANGELOG.md`.
2. Group entries under headings matching repository history: `### 🎯 Core`, `### 📦 \`<name>\` plugin`, `### 📦 \`<name>\` driver`, `### 📦 \`<name>\` middleware`, and `### 📚 Documentation and examples`.
3. Write one STE bullet per line (no hard wrapping, no em-dashes or en-dashes): `- <emoji> **<Topic>**: <concise description>. See <links>.` using `✨` (feature), `🐛` (bug fix), `📦` (dependencies), `🔧` (tests or tooling), `⚠️` (breaking or migration warning), and `📖` (documentation). Remove raw Conventional Commit noise and duplicate commit lines.
4. Keep the exact `release-please` PR body header, both `---` delimiters, the `## X.Y.Z (YYYY-MM-DD)` heading, the footer, and the `autorelease: pending` label.

## 4. Update and Release `roadrunner-server/roadrunner`

1. Update root `go.mod` and `tests/go.mod` separately with `env GOWORK=off go get` and `env GOWORK=off go mod tidy`, then run `go work sync`. Keep Go and PHP versions aligned across `go.mod`, `go.work`, `tests/go.mod`, and `.github/workflows/e2e.yml`.
2. Note for macOS runs: `TestCommandWorkingDir` in `internal/cli/root_test.go` can fail locally on macOS due to `/var` vs `/private/var` symlinks while passing on Linux CI (`Unit tests`). Rely on Linux CI (`Unit tests` and `E2E tests`) as the authoritative gate.
3. Open the dependency-bump PR (`fix(deps): ...`), assign `@rustatian`, set labels and milestone `vX.Y.Z`, and merge after CI passes. Skip `krakozhia` pre-push reviews on small routine release or dependency PRs unless requested.
4. Wait for `release-please.yml` to open or update `chore(master): release X.Y.Z`, curate `CHANGELOG.md` and the PR body (Section 3), and verify every check on the new HEAD SHA, including the separate `CodeQL` check run (not only `Analyze (go)`).
5. Get explicit user approval and merge with `gh pr merge <N> --repo roadrunner-server/roadrunner --merge --delete-branch --subject "chore(master): release X.Y.Z"`.

## 5. Verify Publication, `docs`, `velox`, and Milestones

1. Watch `release-please.yml` on `master` and verify tag `vX.Y.Z` and the GitHub release body (`gh release view vX.Y.Z --repo roadrunner-server/roadrunner --json tagName,isDraft,isPrerelease,body,assets`). If `release-please` logs `"Pull request body did not match"`, restore the `---` delimiters with `gh pr edit` and rerun the workflow.
2. Verify all 5 `release`-event workflows pass and attach **18** assets:
   - `release`: 7 GPG-signed binary archives, `Build docker image` (`spiralscout/roadrunner` and `ghcr.io/roadrunner-server/roadrunner`), and `Submit WinGet manifest` (stable releases).
   - `release_dep`: `linux-amd64.deb`.
   - `release_dep_arm64`: `linux-arm64.deb`.
   - `release_rpm`: `linux-amd64.rpm` and `linux-arm64.rpm`.
   - `release_grpc`: 7 GPG-signed `protoc-gen-php-grpc` archives.
3. Update `roadrunner-server/docs`:
   - Create `releases/vX-Y-Z.md` (`# 🚀 vX.Y.Z 🚀` and `## Changelog`, converting docs links to relative `../...` paths) and add `- [vX.Y.Z](releases/vX-Y-Z.md)` at the top of `## 📚 Releases` in `SUMMARY.md`. Only this release-notes PR may be auto-merged during the release flow.
   - Check open `roadrunner-server/docs` PRs prepared for the release and verify claims against Go and PHP source code. Require explicit user approval before merging any other docs PR (including version-pin updates in `intro/` or `app-server/`).
4. Check `roadrunner-server/velox`: confirm `velox.toml` matches `roadrunner/container/plugins.go` (excluding auto-bundled `informer` and `resetter`, and archived `tcp`). Skip a `velox` release on routine patch releases when neither `velox` nor the plugin set changed, unless the user asks for one.
5. Verify GitHub fields on every issue and fix PR in the release (assignee, labels, issue type, milestone `vX.Y.Z`, and Project #4 status `✅ Done`), then close milestone `vX.Y.Z` and any obsolete empty milestones.

## 6. Post-Release Audit and Cleanup

1. Switch every touched local repository back to `master`, run `git pull --ff-only`, delete merged local branches, and remove temporary files from `/tmp`.
2. Audit open Dependabot alerts across `roadrunner`, `docs`, `velox`, and bundled plugin repositories, and list any deferred PRs or stale plugin tags for follow-up.

## Common Pitfalls

| Pitfall | Correct Action |
| :--- | :--- |
| Stale green checks after pushing `CHANGELOG.md` | Query `commits/<NEW_SHA>/check-runs` and wait for every check on the new HEAD SHA. |
| Merging to `master` while a `release-please` PR is open | Freeze `master` merges until the release PR merges, or re-apply curation afterward. |
| Broken `---` delimiters in a `release-please` PR body | Keep header, both `---` lines, `## X.Y.Z`, footer, and `autorelease: pending` intact. |
| `macos-latest` cancelled with `runner_id: 0` and `steps: []` | On a `CHANGELOG.md`-only commit, verify the 3 facts in Section 2.6 instead of re-running macOS. |
| Mixing root and `tests/` module updates | Run `env GOWORK=off go get` and `go mod tidy` separately in root and `tests/`, then `go work sync`. |
