---
name: rapira-release
description: >-
  Prepares, validates, and merges a Rapira release across rapira-rs/rapira and
  rapira-rs/rapira-rs.github.io. Use this skill when the user asks to prepare,
  audit, or publish a Rapira release, curate release-please notes, update the
  website roadmap and releases page for a version, or merge release PRs.
---

# Rapira Release Runbook

Use this procedure to prepare and merge a Rapira minor or patch release across `rapira-rs/rapira` and `rapira-rs/rapira-rs.github.io`.

## 1. Audit Release Scope

1. Inspect the open `release-please` PR on `rapira-rs/rapira` (branch `release-please--branches--main--components--rapira_core`).
2. List commits since the previous tag with `git log vPREV..origin/main` and map commits to PRs and issues using `gh api repos/rapira-rs/rapira/commits/<sha>/pulls`.
3. Inspect open PRs on `rapira-rs/rapira-rs.github.io` and companion repositories (`rapira-rs/sdk-php`, `rapira-rs/contract`).
4. Check every open website blog post and companion SDK PR for runtime requirements, configuration pins, or operational warnings. If a caveat exists only in a blog post or SDK README, draft the English (`en`) update for canonical reference documentation in `rapira-rs/rapira-rs.github.io`, and after English approval sync across all five locales (`en`, `ru`, `es`, `zh`, `pl`).
5. Triage automated review comments on open website PRs against actual code and docs. Fix valid findings across all five locales and resolve bot review threads without replying.

## 2. Curate `CHANGELOG.md` and `release-please` PR Body

1. Do not push commits to `rapira-rs/rapira` `main` while the `release-please` PR is open, because `release-please` regenerates the PR and overwrites curated notes.
2. Verify each changelog claim against source code or primary dependency sources. Exclude internal CI, test, fuzz, lockfile, and dependency-only commits unless users observe a behavior change.
3. Group curated entries under headings that match existing Rapira releases: `### ⚠️ Breaking Changes`, `### 🎯 Core`, `### 📊 Observability`, and per-plugin headings such as ``### 📦 `http` plugin``, ``### 📦 `grpc` plugin``, and ``### 📦 `static_files` middleware``.
4. Format each bullet on one line using `- <emoji> **Title Case Name**: One or two short sentences, <refs>.` with emojis `✨` (new), `🐛` (fix), `🧹` (change or breaking), and `⚡` (performance). Reference issues as `BUG [#N](...) (thanks @reporter)`, `FR [#N](...)`, or PRs as `[#N](...)`.
5. Get explicit user approval before mutating the `release-please` PR branch or editing its PR body. After approval, check out `release-please--branches--main--components--rapira_core` in a disposable `/tmp` worktree, edit `CHANGELOG.md`, commit with `git commit -s -S -m "docs: summarize X.Y.Z release notes"`, and push without `--force`.
6. Update the `release-please` PR body with `gh pr edit --body-file` so it contains the same curated section. Keep the exact `release-please` header, both `---` delimiters, the `## [X.Y.Z]` heading, the footer (`This PR was generated with Release Please`), and the `autorelease: pending` label.

## 3. Prepare `docs/vX.Y` on `rapira-rs/rapira-rs.github.io`

Create branch `docs/vX.Y` in `rapira-rs/rapira-rs.github.io`. Draft the English (`en`) updates first for user review, then sync all five locales (`en`, `ru`, `es`, `zh`, `pl`):

1. Update `data/roadmap/{meta,en,ru,es,zh,pl}.toml`: move shipped items to `shipped`, promote the next milestone to `active`, and align items with `rapira-rs/rapira` GitHub milestones and open issues.
2. Add `## vX.Y.0 {#vX-Y-0}` to `content/*/docs/releases.md` summarizing user-visible changes and linking to the updated docs pages.
3. Audit documentation pages against `vPREV..origin/main` for feature drift: remove claims about dropped features, document new limits or defaults, and update hardcoded previous-version download URLs in `content/*/docs/installation.md`.
4. Commit the changes with `git commit -s -S` on `docs/vX.Y`. Do not push or open the PR before user confirmation.

## 4. Validate the Combined Website Locally

Validate all open website PRs together with `docs/vX.Y` before pushing or merging:

1. Create a disposable `/tmp` worktree of `rapira-rs/rapira-rs.github.io` at `origin/main` and run `git merge --no-edit` for each open feature PR branch and `docs/vX.Y` to confirm zero merge conflicts.
2. When scripting diff checks inside `rapira-rs.github.io`, pass `--no-ext-diff` to `git diff`.
3. Check changed files for em-dashes, en-dashes, and hard-wrapped prose.
4. Run the full static site validation pipeline in the combined worktree:
   ```fish
   hugo --gc --minify
   pagefind_extended --site public
   lychee --offline --root-dir "$PWD/public" public
   lychee --offline --include-fragments --index-files index.html --root-dir "$PWD/public" public
   ```
5. Confirm `hugo`, `pagefind_extended`, and both `lychee` runs exit with zero errors. Remove the temporary worktree after validation.

## 5. Confirm and Merge

Ask the user for explicit approval before pushing any PR branch or merging any PR. After approval, merge in this order using `gh pr merge <N> --merge --delete-branch --subject "<PR title>"`:

1. Merge open feature and blog PRs on `rapira-rs/rapira-rs.github.io` first so new pages and heading anchors exist on `main`.
2. Rebase `docs/vX.Y` onto updated `origin/main`, push, open the PR, wait for `CI/Build` to pass, merge with `gh pr merge <N> --merge --delete-branch --subject "<PR title>"`, and verify `Deploy to GitHub Pages` succeeds.
3. On `rapira-rs/rapira`, verify the `release-please` PR still has the curated `CHANGELOG.md` commit, intact `---` delimiters in the body, and the `autorelease: pending` label.
4. Check CI on the `release-please` PR. If a changelog-only commit (`docs: summarize X.Y.Z release notes`) triggers macOS arm64 PR CI cancellations due to GitHub hosted runner capacity (`steps: []` with annotation `"The job was not acquired by Runner of type hosted even after multiple attempts"`), verify three facts before merging:
   - The commit diff modifies only `CHANGELOG.md`.
   - The immediately preceding `release-please` commit with identical code and manifests already passed macOS CI.
   - All Linux, Fuzz, Coverage, and format checks passed on the PR head.
   Do not rerun macOS PR CI in that case because extra PR jobs compete with the `build-binaries.yml` release jobs. Report this status clearly and monitor the `Release` workflow after merge.
5. Merge the `release-please` PR with `gh pr merge <N> --merge --delete-branch --subject "<PR title>"`.

## 6. Post-Merge Verification and Cleanup

1. Watch the `Release` workflow triggered by the merge commit on `rapira-rs/rapira`. Verify `release-please` creates tag `vX.Y.0` and a draft GitHub release containing the full curated release notes.
2. If `release-please` logs `"Pull request body did not match"` and creates no tag, restore the missing delimiters with `gh pr edit --body-file` and rerun the `Release` workflow on the merge commit.
3. Sync both local repositories (`rapira/core` and `rapira-rs.github.io`) to `origin/main`, fetch tags (`git fetch --tags --prune`), delete merged local branches, and remove any `/tmp` worktrees.
4. Save a release summary document to `krakozhia` (`project: "rapira"`).
