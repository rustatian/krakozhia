---
name: rust-c-rules
description: Use when planning, writing, editing, testing, reviewing, or optimizing Rust, C, or FFI code, or before dispatching a Rust subagent.
---

# Rust and C Rules

## Mandatory Skill Loading

Before writing, editing, testing, or reviewing any `.rs`, `Cargo.toml`, `.c`, or `.h` file, read every applicable `SKILL.md` and its task-relevant `references/*.md` files below (expand `~` to `$HOME` for file-reading tools).

No exceptions:
- Do not defer skill reads until code review.
- Do not skip skill reads for small fixes, review revisions, or follow-up edits.
- After context compaction, re-read every applicable skill before editing Rust or C code.
- When dispatching a subagent (`invoke_subagent`) to write, fix, or review Rust, C, or FFI code, paste the exact `~/.agents/skills/.../SKILL.md` and `references/*.md` paths into its prompt and instruct it to read them first.

| Task scope | Required skills and key references |
| --- | --- |
| Any Rust code | `~/.agents/skills/rust-best-practices/SKILL.md` plus only the task-relevant chapters: `references/chapter_01.md` (idioms/borrowing), `chapter_02.md` (clippy), `chapter_03.md` (performance), `chapter_04.md` (errors), `chapter_05.md` (testing), `chapter_06.md` (generics/dispatch), `chapter_07.md` (type state), `chapter_08.md` (docs), `chapter_09.md` (pointers/`Send`/`Sync`). Do not read all 9 chapters at once. |
| Async Rust, Tokio, or concurrency | `~/.agents/skills/rust-async-patterns/SKILL.md` (`references/details.md`). Rust edition 2024 supports native `async fn` in traits for static dispatch; use `async-trait` only when dynamic dispatch (`dyn Trait`) is required. |
| C interop, `extern "C"`, `bindgen`, `cbindgen`, or sys crates | `~/.agents/skills/rust-ffi/SKILL.md` (`references/bindgen-cbindgen.md`) |
| Temporal workflows, activities, or workers in Rust | `~/.agents/skills/temporal-developer/SKILL.md` (`references/rust/rust.md` and matching `references/core/*.md`) |
| SQL queries, migrations, or PostgreSQL stores | `~/.agents/skills/postgres-best-practices/SKILL.md` (matching `references/*.md`) |
| Input parsing, auth, file paths, crypto, or commands | `~/.agents/skills/code-security/SKILL.md` (matching `rules/*.md`) |
| Profiling, hot paths, cache layout, or benchmarks | `~/.agents/skills/rust-profiling/SKILL.md` (`references/cargo-flamegraph-setup.md`), `~/.agents/skills/cpu-cache-opt/SKILL.md` (`references/cache-counters.md`), plus `~/.agents/skills/flamegraphs/SKILL.md` and `~/.agents/skills/linux-perf/SKILL.md` when profiling on Linux |

## Unsafe and FFI Soundness

- Document every `unsafe` block with `// SAFETY:` explaining why every precondition holds, and document every `pub unsafe fn` with a `# Safety` doc section.
- Verify pointer validity, alignment, initialization, and Rust aliasing rules before dereferencing or creating references; prefer `NonNull<T>`, `MaybeUninit<T>`, and pointer `.cast()` over raw casts or `mem::zeroed()` on references.
- Never unwind panics across `extern "C"` boundaries, never pass Rust `String` or trait objects directly across FFI, and keep `CString` alive for the duration of `.as_ptr()`.
- Never construct references to unaligned fields of `#[repr(packed)]` structs; copy with `ptr::read_unaligned` or use `addr_of!`.
- Verify `unsafe impl Send`/`Sync` invariants and guard invariants with runtime checks (`assert!`), not `debug_assert!`, when soundness depends on them.

## Engineering and Review Rules

- Use private named structs for multi-field results, stored state, and related parameters in Rust. Never return opaque tuples such as `(usize, usize)`, even in private helpers. Use tuples only when an external API requires them or the types are distinct and immediately clear.
- Prefer calling `libc` directly over adding wrapper crates around OS or POSIX interfaces.
- In Rust and FFI changes, delete single-field wrappers around `Arc` or `Clone` handles when passing `Arc::into_raw`/`Arc::from_raw` or the inner handle directly works.
- Inspect upstream crate struct fields and sibling constructors before adding custom statics so you do not duplicate a resource the dependency already owns.
- During Rust reviews, apply `rust-best-practices`, `rust-async-patterns`, `rust-ffi`, `rust-profiling`, `cpu-cache-opt`, and `code-security` where relevant.
- Ensure `cargo fmt`, `clippy`, `clang-format`, and `clang-tidy` (when C code changes) pass. Keep tests Miri-safe by testing thresholds instead of large copy loops.
- Validate findings on real code paths, fix defects locally, and report remaining items with trigger, likelihood, and cost.
