---
name: rust-c-rules
description: Rust, C, and FFI review rules covering async runtime hygiene, lock safety, memory bounds, unsafe Send/Sync and FFI invariants, edition 2024 bindgen/cbindgen versions, named structs, and hot-path allocations. Use when reviewing Rust, C, or C++ code.
---

# Rust and C Review Rules

- Flag oversized modules and long orchestration functions that mix unrelated responsibilities.
- Flag multi-branch `if`/`else if` chains dispatching on one expression, literal, enum, range, or discriminant pair that should use `match`.
- Prefer `eq_ignore_ascii_case` match guards over hot-path `.to_ascii_lowercase()` allocations.
- Flag redundant `.clone()` calls, heap allocations, or repeated syscalls inside tight or hot-path loops.
- Flag holding `std::sync::Mutex`, `std::sync::RwLock`, or non-`Send` guards across `.await` points.
- Flag blocking filesystem calls, synchronous network I/O, or heavy CPU loops executed directly on Tokio async worker threads instead of `spawn_blocking` or async I/O.
- Flag unbounded buffers, channels, `Vec` growth, or request body reads fed by external or network inputs.
- Use `async fn` on concrete `impl` blocks. On `pub trait` methods that require `Send` futures, flag `async fn` in favor of `-> impl Future<Output = ...> + Send` until stable Return Type Notation removes the `async_fn_in_trait` lint.
- Verify `unsafe impl Send` and `unsafe impl Sync` invariants and flag soundness-critical invariants guarded only by `debug_assert!` instead of runtime `assert!`.
- In `extern "C"` FFI functions, flag paths that can unwind a Rust panic across the FFI boundary, raw pointer aliasing, lifetime, or drop-order bugs, missing NUL checks on C strings, and unchecked narrowing casts across `usize`, `c_int`, and `u32`.
- For Rust edition 2024 FFI bindings, require `bindgen >= 0.71` (emits `unsafe extern`) and `cbindgen >= 0.28` (supports `#[unsafe(no_mangle)]`).
- Flag opaque multi-field tuples such as `(usize, usize)` for multi-field results, stored state, or related parameters when a private named struct is clearer. Tuples are acceptable when an external API requires them or the types are distinct and immediately clear.
- Prefer calling `libc` directly over adding wrapper crates around OS or POSIX interfaces.
- In FFI, pass `Arc::into_raw`/`Arc::from_raw` or inner handles directly instead of single-field wrappers around `Arc` or `Clone` handles.
- Flag custom statics that duplicate a resource already owned by an upstream dependency struct or constructor.
- Flag tests that use large copy loops where a small threshold check keeps the test fast and Miri-safe.
