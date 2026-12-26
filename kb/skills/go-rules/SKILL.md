---
name: go-rules
description: Use when planning, writing, editing, testing, reviewing, or installing Go code, or before dispatching a Go subagent.
---

# Go Rules

## Task-Specific Skill Loading

Read the applicable `SKILL.md` and `references/*.md` files below before writing, editing, testing, or reviewing Go code, and pass those exact paths to `invoke_subagent` and `run_workflow` agents:

| Task scope | Required skills and key references |
| --- | --- |
| Any Go code (before editing and during review) | `~/.agents/skills/use-modern-go/SKILL.md` and run `sh ~/.agents/skills/use-modern-go/scripts/run-tool.sh list --file-path <file>` (call `explain <id...>` for relevant guidelines) |
| Temporal workflows, activities, workers, or local Docker Compose Temporal | `~/.agents/skills/temporal-developer/SKILL.md` (`references/go/go.md` and matching `references/core/*.md`, `references/go/*.md`); for Temporal metrics or alerts use `~/.agents/skills/temporal-observability/SKILL.md` |
| PostgreSQL schema, queries, indexes, migrations, or `pgx` store code | `~/.agents/skills/postgres-best-practices/SKILL.md` (matching `references/*.md`) |

## Coding and Review Rules

- When a change replaces an old code path (channel, goroutine, or helper), check all callers and remove the superseded path instead of keeping both branches.
- Return a named struct with explicit methods (for example `Close() error`) instead of multiple opaque callbacks or values (for example `(func(), func(), error)`).
- Keep Go methods under 350 lines. Split large wiring, setup, or handler functions into logical blocks or separate files.
- Before finishing any Go code change or Go code review, run `gofmt -l` on changed Go files (format with `gofmt -w`), and when `.golangci.yml` or `.golangci.yaml` exists or CI runs `golangci-lint`, run `golangci-lint run` with the build tags and flags from `.github/workflows` (such as `--build-tags=race ./...`, plus `env GOOS=windows GOARCH=amd64 golangci-lint run` when CI lints Windows). Fix genuine findings cleanly, and add a narrow `//nolint:<linter> // <reason>` directive only for verified false positives.
- When rewriting a Go `for range` string parser to byte slicing (`s[start:end]`) for data serialized to JSON, check depth and size limits before scanning or normalizing, keep a `!utf8.ValidString(seg)` slow path that normalizes invalid bytes one-for-one with `for _, r := range s` (do not use `strings.ToValidUTF8`, which collapses adjacent invalid bytes), verify inlining and stack residency with `go build -gcflags='-m'`, and guard zero-allocation paths with `testing.AllocsPerRun`.
- In `testing/synctest` tests, create all contexts, channels, and leases inside the `synctest.Test` bubble (never pass an outer `cancelCtx` whose `.Done()` initializes inside the bubble), and do not use `synctest.Wait()` to observe goroutines blocked on `sync.Mutex` or `sync.RWMutex` (mutex waits are not durably blocking).
- When building or installing Go CLI binaries on this workstation, use the default `GOBIN` from `go env` instead of overriding `GOBIN=$HOME/.local/bin`.
