---
name: temporal-developer
description: Static code review rules for Temporal workflows, activities, workers, queries, updates, signals, Nexus, determinism, and payload limits in Go and Rust. Use when reviewing Temporal code in Go or Rust.
---

# Temporal Review Rules (Go and Rust)

Use this skill for static review of Temporal workflows, activities, and workers in Go and Rust. Repository-specific `AGENTS.md` rules take precedence over general patching or versioning recommendations (for example, single-user deployments that upgrade host and workers together may forbid `GetVersion` and patching).

Read the matching reference file before reporting findings:
- Core limits, determinism, handlers, and anti-patterns: `references/core-determinism.md`
- Go SDK traps and error handling: `references/go-gotchas.md`
- Rust SDK (`temporalio-sdk` v1.x) macros and traps: `references/rust-sdk.md`
