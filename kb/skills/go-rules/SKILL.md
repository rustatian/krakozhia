---
name: go-rules
description: Go coding, review, test workspace, installation, and Gemini API token sizing rules. Use when writing, reviewing, or installing Go code.
---

# Go Rules

- Use guard clauses and early returns to avoid deep nesting.
- Pass large structs by pointer to prevent copying.
- Return a named struct with explicit methods (for example `Close() error`) instead of multiple opaque callbacks or values (for example `(func(), func(), error)`).
- Keep methods under 350 lines. Split large wiring, setup, or handler functions into logical blocks or separate files.
- Use typed structs instead of `map[string]any` for JSON responses. Use Go enums for status fields instead of raw strings.
- Use `switch` with a `default` branch instead of `if-else` chains for driver dispatch or similar branching.
- On every Go code review step, run the `use-modern-go` skill (`list` and relevant `explain` checks for the repository's Go version) and verify changed Go code follows every applicable guideline.
- When building or installing Go CLI binaries on the workstation, run `go install` in `fish` with the default `GOBIN` instead of overriding `GOBIN=$HOME/.local/bin`.
- When calling Gemini models with thinking enabled (`ThinkingLevelLow` or higher) and structured JSON output, set `MaxOutputTokens` to at least `4096` so thought tokens do not truncate the JSON response.
