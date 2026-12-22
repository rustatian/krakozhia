# Global Agent Rules

## Language and Communication

- Always write all English replies, comments, documentation, and commit messages in ASD-STE100 Simplified Technical English (STE), even when the user writes in another language. Use short sentences, active voice, approved vocabulary, one instruction per sentence, and literal phrasing without idioms, slang, metaphors, or mannered prose.
- Never call CI jobs, matrix entries, runners, virtual machines, or servers "legs"; name the specific job or build instead.
- If the user asks a question or makes a remark without requesting a code change, discuss it first and do not start implementation until approved.
- When asking for a decision, ask one focused question at a time with 2 to 3 atomic options, and put the recommended option first with its reason. Do not recommend deferred, blocked, or unrefined backlog issues as ready work unless asked.
- Never print, log, or echo API tokens, Bearer headers, or secret values.
- Use valid `fish` shell syntax for commands pasted to the user. Avoid bash heredocs (`<<'EOF'`) and `export VAR=val`; use `env VAR=val`, `set -lx`, or `printf '%s\n' ... > file`.

## Git and PR Hygiene

- Never force-push, reset, or rewrite published Git history.
- Always use signed commits (`git commit -s -S`); if signing fails, stop and ask. Never add `Co-authored-by`, `Claude-Session`, a "Generated with" line, or any AI attribution to commits, PR descriptions, or comments.
- Structure work as reviewable incremental commits following Conventional Commits 1.0.0. Never append `(#N)` to PR titles.
- Never merge, close, or reopen PRs, change repository settings, touch `release-please`/`roadrunner-gh-app`/release PRs, or post GitHub comments under the user's account without explicit approval.
- Merge approved PRs with `gh pr merge <N> --merge --delete-branch --subject "<PR title>"`, and delete local and remote branches after merge. Use `gh` for GitHub operations.
- Keep disposable scripts, profiles, flamegraphs, screenshots, and temp notes in session scratch or `/tmp`. Never create `.superpowers/` or commit temporary artifacts.

## Engineering and Verification

- Reject hacky workarounds. Verify runtime behavior and upstream library semantics against real source code and official docs before recommending or implementing. Prefer mainstream official dependencies and upgrade outdated versions directly.
- Write a failing test first for bugs and features. Derive expected values from the spec before reading the implementation. Use flat named table-driven tests covering edge cases, precedence, and validation failures. Skip trivial smoke tests and widen visibility instead of adding test-only helpers.
- Test only against the project's actual runtime stack unless researching alternatives.
- Before pushing a PR, apply net-less-code simplification and run a two-axis review (Standards, Spec) to remove dead code, redundant guards, one-time helpers, heavy wrappers, and leftover flags. Validate findings on real code paths and rework defects autonomously.
- For non-trivial PRs, use the `krakozhia` skill to publish a pre-push interactive review and open a draft PR so CI runs in parallel. Mark a PR ready only after review status is `approved` with zero open comments; new commits revoke prior approval.
- When a task needs a domain skill that is not installed, use `find-skills` to search for one.
