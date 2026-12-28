---
name: roadrunner-release
description: Use when preparing, auditing, curating, or publishing a RoadRunner release or plugin release across roadrunner-server repositories, roadrunner-server/docs, and roadrunner-server/velox, including release-please PR curation, GitHub milestones, and post-release verification.
---

# RoadRunner Release Runbook

Follow `docs-and-pr-rules` for shared PR, `release-please` delimiter/freeze/recovery, and cancelled macOS CI rules. Follow `roadrunner-rules` for issue fields and Go workspace isolation.

## 1. Audit Release Scope and Milestone

1. Create milestone `vX.Y.Z` on `roadrunner-server/roadrunner` (required for patch and minor releases) and assign closed issues and fix PRs to it.
2. Inspect open issues, merged PRs, and open `release-please` PRs across `roadrunner`, shared libraries (`api-go`, `api-plugins`, `context`, `endure`, `errors`, `events`, `goridge`, `pool`, `priority_queue`, `tcplisten`), bundled plugins, `roadrunner-server/docs`, and `roadrunner-server/velox`.
3. Check upstream Go dependency changelogs for security and bug fixes before selecting version bumps.
4. Exclude archived or retired plugins: never release, update, or add `roadrunner-server/tcp` (archived), `gzip`, or `zstd` (replaced by `compression`).
5. Handle `temporalio/roadrunner-temporal` separately: check replay nondeterminism (`[TMPRL1100]`) before bumping or merging, fill PR sidebar fields (`Assignees`: PR author and `rustatian`; `Labels`: `B-bug` or `C-enhancement`; no Project `#4` or milestones), and publish manually with a signed tag (`git tag -s vX.Y.Z <sha> -m "vX.Y.Z"` and `git push origin vX.Y.Z`) plus `gh release create vX.Y.Z --title "vX.Y.Z" --notes-file <file> --latest --verify-tag` (include `⚠️` warnings for replay changes).
6. Confirm scope, plugin list, and deferred items with the user before mutating repos.

## 2. Release Libraries and Plugins in Dependency Order

1. Order: shared libraries (`api-go` first if changed) -> core hubs (`logger`, `server`, `rpc`, `jobs`, `status`, `kv`, `metrics`) -> leaf plugins and drivers.
2. After user approval, check out `release-please--branches--master`, curate `CHANGELOG.md` (Section 3), commit with `git commit -s -S -m "docs: update the <repo> v<X.Y.Z> release notes"`, push without `--force`, and mirror the body with `gh pr edit <N> --repo roadrunner-server/<repo> --body-file /tmp/<repo>-body.md` (delete the temp file afterward).
3. Verify CI checks against the **new** commit SHA before merging:
   ```fish
   gh api repos/roadrunner-server/<repo>/commits/<NEW_SHA>/check-runs --jq '.check_runs[] | "\(.name): \(.status)/\(.conclusion)"'
   ```
4. Apply the `docs-and-pr-rules` cancelled-macOS-CI check if needed. After user approval, merge each PR and watch the post-merge `release-please` workflow until tag `v<X.Y.Z>` and release notes exist (`gh release view v<X.Y.Z> --repo roadrunner-server/<repo> --json tagName,body,publishedAt`) before updating `roadrunner`.

## 3. Curate `CHANGELOG.md` and `release-please` PR Bodies

1. Replace `## [X.Y.Z](...) (YYYY-MM-DD)` with `## X.Y.Z (YYYY-MM-DD)`. Keep `releases: [docs](https://docs.roadrunner.dev/docs/releases)` at the top of `roadrunner/CHANGELOG.md`.
2. Group under: `### 🎯 Core`, `### 📦 \`<name>\` plugin`, `### 📦 \`<name>\` driver`, `### 📦 \`<name>\` middleware`, and `### 📚 Documentation and examples`.
3. Format one bullet per line: `- <emoji> **<Topic>**: <concise description>. See <links>.` with `✨` (feature), `🐛` (bug fix), `📦` (dependencies), `🔧` (tests or tooling), `⚠️` (breaking or migration warning), and `📖` (documentation). Remove raw Conventional Commit noise and duplicates.

## 4. Update and Release `roadrunner-server/roadrunner`

1. Align plugin dependencies and Go/PHP versions across `go.mod`, `go.work`, `tests/go.mod`, and `.github/workflows/e2e.yml`. Update root and `tests/` separately with `env GOWORK=off`, then run `go work sync`.
2. `TestCommandWorkingDir` in `internal/cli/root_test.go` can fail locally on macOS (`/var` vs `/private/var`); rely on Linux CI (`Unit tests` and `E2E tests`) as the gate.
3. Open `fix(deps): ...` PR, fill sidebar fields and milestone `vX.Y.Z`, get approval, and merge after CI passes (skip `krakozhia` pre-push reviews on small routine release or dependency PRs unless requested).
4. Curate the `chore(master): release X.Y.Z` PR (Section 3), verify every check on the new HEAD SHA including the separate `CodeQL` check run (not only `Analyze (go)`), get approval, and merge.

## 5. Verify Publication, `docs`, `velox`, and Milestones

1. Verify tag `vX.Y.Z`, GitHub release body, and all 5 `release`-event workflows attaching **18** assets:
   - `release`: 7 GPG-signed binary archives, Docker images (`spiralscout/roadrunner` and `ghcr.io/roadrunner-server/roadrunner`), and `Submit WinGet manifest` (stable releases).
   - `release_dep`: `linux-amd64.deb`.
   - `release_dep_arm64`: `linux-arm64.deb`.
   - `release_rpm`: `linux-amd64.rpm` and `linux-arm64.rpm`.
   - `release_grpc`: 7 GPG-signed `protoc-gen-php-grpc` archives.
2. In `roadrunner-server/docs`, add `releases/vX-Y-Z.md` (`# 🚀 vX.Y.Z 🚀` and `## Changelog`, using relative `../...` docs links) and add `- [vX.Y.Z](releases/vX-Y-Z.md)` at the top of `## 📚 Releases` in `SUMMARY.md`. Only this release-notes PR may be auto-merged during the release flow; all other docs PRs require explicit approval.
3. In `roadrunner-server/velox`, confirm `velox.toml` matches `roadrunner/container/plugins.go` (excluding auto-bundled `informer` and `resetter`, and archived `tcp`). Skip a `velox` release on routine patch releases when neither `velox` nor the plugin set changed unless requested.
4. Verify GitHub fields on every issue and fix PR in the release (`Status`: `✅ Done`), then close milestone `vX.Y.Z` and any obsolete empty milestones.

## 6. Post-Release Audit and Cleanup

1. Switch touched local repos back to `master`, run `git pull --ff-only`, delete merged local branches, and remove `/tmp` temp files.
2. Audit open Dependabot alerts across `roadrunner`, `docs`, `velox`, and bundled plugins, and list deferred PRs or stale plugin tags.
