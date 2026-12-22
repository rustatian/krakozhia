---
name: rust-c-rules
description: Rust and C engineering, FFI wrapper minimization, tuple rules, and review skill guidance. Use when writing or reviewing Rust, C, or FFI code.
---

# Rust and C Rules

- Use private named structs for multi-field results, stored state, and related parameters in Rust. Never return opaque tuples such as `(usize, usize)`, even in private helpers. Use tuples only when an external API requires them or the types are distinct and immediately clear.
- Prefer calling `libc` directly over adding wrapper crates around OS or POSIX interfaces.
- In Rust and FFI changes, delete single-field wrappers around `Arc` or `Clone` handles when passing `Arc::into_raw`/`Arc::from_raw` or the inner handle directly works.
- Inspect upstream crate struct fields and sibling constructors before adding custom statics so you do not duplicate a resource the dependency already owns.
- During Rust reviews, apply `rust-best-practices`, `rust-async-patterns`, `m10-performance`, and `cpu-cache-opt` where relevant.
- Ensure `cargo fmt`, `clippy`, `clang-format`, and `clang-tidy` (when C code changes) pass. Keep tests Miri-safe by testing thresholds instead of large copy loops.
- Validate findings on real code paths, fix defects locally, and report remaining items with trigger, likelihood, and cost.
