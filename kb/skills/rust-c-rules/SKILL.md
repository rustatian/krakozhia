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
| Temporal workflows, activities, or workers in Rust | `~/.agents/skills/temporal-developer/SKILL.md` (`references/rust/rust.md` and matching `references/core/*.md`) |
| SQL queries, migrations, or PostgreSQL stores | `~/.agents/skills/postgres-best-practices/SKILL.md` (matching `references/*.md`) |

## Unsafe and FFI Soundness

- Document every `unsafe` block with `// SAFETY:` explaining why every precondition holds, and document every `pub unsafe fn` with a `# Safety` doc section.
- Verify pointer validity, alignment, initialization, and Rust aliasing rules before dereferencing or creating references; prefer `NonNull<T>`, `MaybeUninit<T>`, and pointer `.cast()` over raw casts or `mem::zeroed()` on references.
- Never unwind panics across `extern "C"` boundaries, never pass Rust `String` or trait objects directly across FFI, and keep `CString` alive for the duration of `.as_ptr()`.
- Never construct references to unaligned fields of `#[repr(packed)]` structs; copy with `ptr::read_unaligned` or use `addr_of!`.
- Verify `unsafe impl Send`/`Sync` invariants and guard invariants with runtime checks (`assert!`), not `debug_assert!`, when soundness depends on them.
- For Rust edition 2024 FFI bindings, use `bindgen >= 0.71` (emits `unsafe extern`) and `cbindgen >= 0.28` (supports `#[unsafe(no_mangle)]`).

## Engineering and Review Rules

- Use private named structs for multi-field results, stored state, and related parameters in Rust. Never return opaque tuples such as `(usize, usize)`, even in private helpers. Use tuples only when an external API requires them or the types are distinct and immediately clear.
- In Rust edition 2024, use native `async fn` in traits for static dispatch; use `async-trait` only when dynamic dispatch (`dyn Trait`) is required.
- Prefer calling `libc` directly over adding wrapper crates around OS or POSIX interfaces.
- In Rust and FFI changes, delete single-field wrappers around `Arc` or `Clone` handles when passing `Arc::into_raw`/`Arc::from_raw` or the inner handle directly works.
- Inspect upstream crate struct fields and sibling constructors before adding custom statics so you do not duplicate a resource the dependency already owns.
- When profiling Rust binaries, build with debug info and frame pointers (`RUSTFLAGS="-C force-frame-pointers=yes"`), disable ASLR on Linux (`setarch $(uname -m) -R`) when comparing runs, and inspect binary or monomorphization size with `cargo-bloat` and `cargo-llvm-lines`.
- Ensure `cargo fmt`, `clippy`, `clang-format`, and `clang-tidy` (when C code changes) pass. Keep tests Miri-safe by testing thresholds instead of large copy loops.
- Validate findings on real code paths, fix defects locally, and report remaining items with trigger, likelihood, and cost.
