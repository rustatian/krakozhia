---
name: go-rules
description: Go review rules for superseded code paths, named return structs, method length limits, and testing/synctest traps. Use when reviewing Go code.
---

# Go Review Rules

- When a change replaces an old code path (channel, goroutine, or helper), check all callers with `rg` and flag any leftover superseded branch.
- Prefer a named struct with explicit methods (for example `Close() error`) over multiple opaque return callbacks or values (for example `(func(), func(), error)`).
- Flag Go methods over 350 lines that mix wiring, setup, or handler logic and should be split into logical blocks or separate files.
- In `testing/synctest` tests, verify that all contexts, channels, and leases are created inside the `synctest.Test` bubble (flag any outer `cancelCtx` whose `.Done()` initializes inside the bubble).
- In `testing/synctest` tests, flag `synctest.Wait()` used to observe goroutines blocked on `sync.Mutex` or `sync.RWMutex`, because mutex waits are not durably blocking.
- Flag `//nolint:<linter>` directives that lack a concrete reason comment, or broad directives that suppress unrelated findings.
