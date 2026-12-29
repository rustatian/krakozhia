---
name: rapira-rules
description: Cross-repo architectural, naming, packaging, and documentation rules for rapira-rs repositories. Use when reviewing any Rapira repository.
---

# Rapira Cross-Repo Review Rules

- Only mention `php-src` when citing external sources or behaviors. Flag references to competing projects such as FrankenPHP in documentation, comments, or user-facing strings.
- Flag configuration limit keys that use `max_*` instead of `<resource>_limit_<unit>` (for example `memory_limit_mb` and `key_limit_bytes`).
- Flag `rapira` changes to code, config, CLI flags, PHP APIs, or observable behavior that lack matching documentation updates in `rapira-rs/rapira-rs.github.io` (mention as a doc follow-up if the docs live in the separate website repo).
- In `rapira-rs.github.io`, flag library examples tied strictly to one library when they should be framed as general principles for the technology class.
- Keep Distroless images in `rapira-rs/rapira` so final assembly reuses existing Trixie PHP build stages.
- Maintain the Windows port in `rapira-windows` instead of mixing Windows and Unix code with `cfg` flags in the main `rapira` repository.
- Flag NTS PHP usage in new work. Exclude Intel macOS (macOS target is arm64 only). Publish PGO profiles only for Linux (`x86-64` and `arm64`).
- Keep `rapira php` restricted to classic blocking PHP execution. Flag server plugin classes, server Tokio runtimes, or Temporal bindings exposed in `rapira php`; keep Temporal strictly in `rapira serve`.
- In `rapira_bundle` tests intended to run under Miri, flag foreign C `ZSTD_createCCtx` paths outside pure-Rust module scope (such as `vfs::`).
- Flag `.cargo/config.toml` changes that hardcode workstation-only `PHP_CONFIG` paths intended for cross-machine sync.
