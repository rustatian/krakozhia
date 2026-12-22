---
name: python-rules
description: Python typing, warning hygiene, asyncio I/O, instance state, and error response rules. Use when writing or reviewing Python code.
---

# Python Rules

- Use modern union syntax (`X | None`) instead of `typing.Optional`.
- Do not disable warnings without a concrete technical reason.
- Do not call synchronous `requests` on an `asyncio` event loop; use async clients and methods.
- Avoid shared mutable class attributes across instances. Store per-instance state on `self` and keep loggers module-global.
- Return typed error responses instead of `IsOk`-style boolean flags.
