---
name: rust-c-rules
description: Use when planning, writing, editing, testing, reviewing, or optimizing Rust, C, or FFI code, or before dispatching a Rust subagent.
---

# Rust and C Rules

## Task-Specific Skill Loading

Read the applicable `SKILL.md` and `references/*.md` files below when touching these domains, and pass those exact paths to `invoke_subagent` and `run_workflow` agents:

| Task scope | Required skills and key references |
| --- | --- |
| Temporal workflows, activities, or workers in Rust | `~/.agents/skills/temporal-developer/SKILL.md` (`references/rust/rust.md` and matching `references/core/*.md`) |
| SQL queries, migrations, or PostgreSQL stores | `~/.agents/skills/postgres-best-practices/SKILL.md` (matching `references/*.md`) |

## Unsafe, FFI, and Engineering Rules

- Keep Rust modules and functions concise. Split oversized files, long wiring or orchestration functions, and deep `if`/`else` chains into small cohesive modules and typed enums or structs.
- Replace multi-branch `if`/`else if` chains (or sequential value-equality `if` returns) that dispatch on one expression, string or path literal, enum, numeric range, or small discriminant pair with a `match` expression. Keep `if`/`else if` only for unrelated boolean predicates or lazy fallible parsers, and avoid heap allocations such as `.to_ascii_lowercase()` on hot paths when `eq_ignore_ascii_case` match guards fit.
- Use `async fn` on concrete `impl` blocks. On `pub trait` methods that require `Send` futures, use `-> impl Future<Output = ...> + Send` until stable Return Type Notation removes the `async_fn_in_trait` lint.
- Verify `unsafe impl Send`/`Sync` invariants and guard soundness-critical invariants with runtime `assert!`, not `debug_assert!`.
- For Rust edition 2024 FFI bindings, use `bindgen >= 0.71` (emits `unsafe extern`) and `cbindgen >= 0.28` (supports `#[unsafe(no_mangle)]`).
- Use private named structs for multi-field results, stored state, and related parameters in Rust. Never return opaque tuples such as `(usize, usize)`, even in private helpers. Use tuples only when an external API requires them or the types are distinct and immediately clear.
- Prefer calling `libc` directly over adding wrapper crates around OS or POSIX interfaces.
- In Rust and FFI changes, delete single-field wrappers around `Arc` or `Clone` handles when passing `Arc::into_raw`/`Arc::from_raw` or the inner handle directly works.
- Inspect upstream crate struct fields and sibling constructors before adding custom statics so you do not duplicate a resource the dependency already owns.
- When profiling Rust binaries, build with debug info and frame pointers (`RUSTFLAGS="-C force-frame-pointers=yes"`), disable ASLR on Linux (`setarch $(uname -m) -R`) when comparing runs, and inspect binary or monomorphization size with `cargo-bloat` and `cargo-llvm-lines`.
- Run `clang-format` and `clang-tidy` when C or C++ code changes. Keep tests Miri-safe by testing thresholds instead of large copy loops.
