---
name: rapira-rules
description: Engineering, verification, release, docs, and packaging rules for rapira, rapira-windows, and rapira-rs.github.io. Use when working in any Rapira repository.
---

# Rapira Rules

- Only mention `php-src` when citing external sources or behaviors; do not mention competing projects such as FrankenPHP in documentation or communications.
- Always verify assumptions directly against core dependency sources (`php-src` under `third-party/`, Temporal `sdk-rust`, `hyper`, `tokio`, `connectrpc`, `crossbeam`, `mimalloc`, and Rust `std`) instead of relying on memory.
- Treat a repeatable performance regression as a blocker. Compare throughput and latency with the baseline under the same load, and keep independent fixes separate from a regressing refactor.
- Name configuration limit keys with the `<resource>_limit_<unit>` pattern (for example `memory_limit_mb` and `key_limit_bytes`), not `max_*`.
- Keep all issues and subtasks in the main `rapira` repository even when they target external repositories.
- Whenever code, config, CLI flags, PHP APIs, or observable behavior change in `rapira`, check `rapira-rs/rapira-rs.github.io` and update affected docs across all five locales (`en`, `ru`, `es`, `zh`, `pl`).
- Keep Distroless images in `rapira-rs/rapira` so final assembly reuses existing Trixie PHP build stages.
- Maintain the Windows port in `rapira-windows` instead of mixing Windows and Unix code via cfg flags in the main repo.
- Use `third-party/php-src` (or standard prefixes under `~/.local/share/`) for PHP source and builds; do not place PHP builds in scratch folders.
- Do not use NTS PHP for new work. Exclude Intel macOS (arm64 only on macOS). Publish PGO profiles only for Linux (`x86-64` and `arm64`).
- Keep `rapira php` restricted to classic blocking PHP execution. Never expose server plugin classes, server Tokio runtimes, or Temporal bindings in `rapira php`; keep Temporal strictly in `rapira serve`. Never break existing PHP contracts.
- During releases, update `rapira-rs.github.io/data/roadmap/` across all five locales to match shipped and active GitHub milestones.
- In `rapira-rs.github.io`, frame library examples as general principles for the technology class rather than tying rules to one library.

## Miri and Valgrind Verification

Before pushing non-trivial Rust, FFI, concurrency, or C SAPI changes, keep `rust-toolchain.toml` on stable and run:

```sh
CARGO_TARGET_DIR=target/miri PHP_CONFIG=$HOME/.local/share/php-zts/bin/php-config LD_LIBRARY_PATH=$HOME/.local/share/php-zts/lib RUSTFLAGS="--cfg tokio_unstable" cargo +nightly miri test -p <crate>
```

For `rapira_sapi`, pass `--no-fail-fast -- --skip failing_budget_reservation_does_not_block_fitting_request` (that stress test spins 100,000 unyielding iterations under Miri).

For Linux Valgrind, build `target/zts-debug/debug/rapira` with `PHP_CONFIG=$HOME/.local/share/php-zts-debug/bin/php-config`, keep temp fixtures in session scratch, and run:

```sh
USE_ZEND_ALLOC=0 LD_LIBRARY_PATH=$HOME/.local/share/php-zts-debug/lib valgrind --leak-check=full --show-leak-kinds=definite,indirect --track-origins=yes target/zts-debug/debug/rapira <args>
```

Require 0 bytes definitely or indirectly lost and zero invalid reads, writes, frees, or `rapira`-origin uninitialized warnings.
