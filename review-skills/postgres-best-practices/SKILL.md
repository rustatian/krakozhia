---
name: postgres-best-practices
description: Static review rules for PostgreSQL 15 through 18 schema design, lock-safe migrations, indexing, query patterns, transaction isolation, and RLS security. Use when reviewing SQL, migrations, or PostgreSQL store code.
---

# PostgreSQL Review Rules (PG15 to PG18)

PostgreSQL 14 reached EOL in November 2026. Target PG15 through PG18+ features unless the repository explicitly pins an older version (verify PG19-specific changes directly against PG19 behavior when applicable).

Read the matching reference file before reporting findings:
- PG15+ to PG18+ factual changes and new APIs: `references/pg17-18.md`
- Lock-safe migrations, indexing, query, transaction, and RLS traps: `references/migrations-and-queries.md`
