---
name: swift-concurrency-pro
description: Static review rules for Swift concurrency correctness, modern Swift 6.2 APIs, and async/await pitfalls. Use when reviewing Swift concurrency code.
license: MIT
metadata:
  author: Paul Hudson
  version: "1.0"
---

# Swift Concurrency Pro

## Core Instructions

- Target Swift 6.2 or later with strict concurrency checking.
- Compare concurrency build settings across targets/packages before assuming behavior matches.
- Prefer structured concurrency (`withTaskGroup`) over unstructured (`Task {}`).
- Prefer Swift concurrency over GCD for new code (GCD remains acceptable in low-level, framework interop, or synchronous lock/queue paths).
- Prefer `async`/`await` over closure-based variants when an API offers both.
- Flag newly introduced third-party concurrency frameworks unless the repository already depends on them.
- Do not silence compiler errors with `@unchecked Sendable`. Prefer actors, value types, or `sending` parameters; restrict `@unchecked Sendable` to provably thread-safe internally locked types.

## References

Load only the references matching the task:

- `references/new-features.md` - Swift 6.2 default actor isolation, isolated conformances, caller-actor async behavior, `@concurrent`, `Task.immediate`, task naming, priority escalation.
- `references/actors.md` - Actor reentrancy, shared-state annotations, global actor inference, isolation patterns.
- `references/structured.md` - Task groups over loops, discarding task groups, concurrency limits.
- `references/unstructured.md` - `Task` vs `Task.detached`, when `Task {}` is a smell.
- `references/cancellation.md` - Cancellation propagation, cooperative checking, broken cancellation patterns.
- `references/async-streams.md` - `AsyncStream` factory, continuation lifecycle, back-pressure.
- `references/bridging.md` - Checked continuations, wrapping legacy APIs, `@unchecked Sendable`.
- `references/interop.md` - Migrating from GCD, `Mutex`/locks, completion handlers, delegates, Combine.
- `references/bug-patterns.md` - Common concurrency failure modes and fixes.
- `references/diagnostics.md` - Strict-concurrency compiler errors, protocol conformance fixes, remedies.
- `references/testing.md` - Async test strategy with Swift Testing, race detection, avoiding timing-based tests.
