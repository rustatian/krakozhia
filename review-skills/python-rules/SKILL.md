---
name: python-rules
description: Python warning hygiene, sqlite3 connection closing, instance state, logger scope, and typed error response rules. Use when reviewing Python code.
---

# Python Review Rules

- Flag code or test configs that disable warnings without a concrete technical reason.
- Flag `sqlite3.connect(...)` used directly in a `with` block without `contextlib.closing(...)`, because `sqlite3.Connection.__exit__` commits or rolls back transactions without closing the connection.
- Flag per-instance mutable state stored on classes or module globals instead of `self`, and flag loggers created per instance instead of at module scope.
- Flag `IsOk`-style boolean flags used instead of typed error responses.
