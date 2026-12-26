---
name: python-rules
description: Python warning hygiene, instance state, and typed error response rules. Use when writing or reviewing Python code.
---

# Python Rules

- Do not disable warnings without a concrete technical reason.
- Store per-instance state on `self` and keep loggers module-global.
- Return typed error responses instead of `IsOk`-style boolean flags.
