---
name: go-rules
description: Use when planning, writing, editing, testing, reviewing, or installing Go code, or before dispatching a Go subagent.
---

# Go Rules

## Mandatory Skill Loading

Before writing, editing, testing, or reviewing any `.go` or `go.mod` file, read every applicable `SKILL.md` and its task-relevant `references/*.md` files below (expand `~` to `$HOME` for file-reading tools).

No exceptions:
- Do not defer skill reads until code review.
- Do not skip skill reads for small fixes, review revisions, or follow-up edits.
- After context compaction, re-read every applicable skill before editing Go code.
- When dispatching a subagent (`invoke_subagent`) to write, fix, or review Go code, paste the exact `~/.agents/skills/.../SKILL.md` and `references/*.md` paths into its prompt and instruct it to read them first.

| Task scope | Required skills and key references |
| --- | --- |
| Any Go code (before editing and during review) | `~/.agents/skills/use-modern-go/SKILL.md` and run `sh ~/.agents/skills/use-modern-go/scripts/run-tool.sh list --file-path <file>` (call `explain <id...>` for relevant guidelines) |
| Temporal workflows, activities, workers, or local Docker Compose Temporal | `~/.agents/skills/temporal-developer/SKILL.md` (`references/go/go.md` and matching `references/core/*.md`, `references/go/*.md`); for Temporal metrics or alerts use `~/.agents/skills/temporal-observability/SKILL.md` |
| PostgreSQL schema, queries, indexes, migrations, or `pgx` store code | `~/.agents/skills/postgres-best-practices/SKILL.md` (matching `references/*.md`) |
| Input handling, auth, HTTP/gRPC endpoints, file I/O, subprocesses, or crypto | `~/.agents/skills/code-security/SKILL.md` (matching `rules/*.md`) |

## Coding and Review Rules

- Use guard clauses and early returns to avoid deep nesting. When a change replaces an old code path (channel, goroutine, or helper), check all callers and remove the superseded path instead of keeping both branches.
- Pass large structs by pointer to prevent copying.
- Return a named struct with explicit methods (for example `Close() error`) instead of multiple opaque callbacks or values (for example `(func(), func(), error)`).
- Keep methods under 350 lines. Split large wiring, setup, or handler functions into logical blocks or separate files.
- Use typed structs instead of `map[string]any` for JSON responses. Use Go enums for status fields instead of raw strings.
- Use `switch` with a `default` branch instead of `if-else` chains for driver dispatch or similar branching.
- Before editing Go code and on every Go code review step, run the `use-modern-go` skill (`list` and relevant `explain` checks for the repository's Go version) and verify changed Go code follows every applicable guideline.
- Before finishing any Go code change or Go code review, run `gofmt -l` on changed Go files (format with `gofmt -w`), and when `.golangci.yml` or `.golangci.yaml` exists or CI runs `golangci-lint`, run `golangci-lint run` with the build tags and flags from `.github/workflows` (such as `--build-tags=race ./...`, plus `GOOS=windows GOARCH=amd64 golangci-lint run` when CI lints Windows). Evaluate each reported finding against the real code: fix genuine issues cleanly, and add a narrow `//nolint:<linter> // <reason>` directive only for verified false positives rather than forcing awkward workarounds.
- When rewriting a Go `for range` string parser to byte slicing (`s[start:end]`) for data serialized to JSON, check depth and size limits before scanning or normalizing, keep a `!utf8.ValidString(seg)` slow path that normalizes invalid bytes one-for-one with `for _, r := range s` (do not use `strings.ToValidUTF8`, which collapses adjacent invalid bytes), verify inlining and stack residency with `go build -gcflags='-m'`, and guard zero-allocation paths with `testing.AllocsPerRun`.
- In `testing/synctest` tests, create all contexts, channels, and leases inside the `synctest.Test` bubble (never pass an outer `cancelCtx` whose `.Done()` initializes inside the bubble), and do not use `synctest.Wait()` to observe goroutines blocked on `sync.Mutex` or `sync.RWMutex` (mutex waits are not durably blocking).
- When building or installing Go CLI binaries on the workstation, run `go install` in `fish` with the default `GOBIN` instead of overriding `GOBIN=$HOME/.local/bin`.
- When calling Gemini models with thinking enabled (`ThinkingLevelLow` or higher) and structured JSON output, set `MaxOutputTokens` to at least `4096` so thought tokens do not truncate the JSON response.
