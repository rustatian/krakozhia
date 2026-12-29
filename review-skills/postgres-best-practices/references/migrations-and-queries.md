# PostgreSQL Migrations, Indexing, Queries, Isolation, and RLS

## Schema and Keys

- Use `bigint GENERATED ALWAYS AS IDENTITY` instead of `serial` or `bigserial`.
- Prefer `uuidv7()` (PG18+) over random `gen_random_uuid()` to prevent B-tree fragmentation.
- Use `timestamptz` (not `timestamp`) and `text` + `CHECK` (not `varchar(n)`). Use unquoted `snake_case`.
- Expression indexes on `timestamptz` must be immutable (for example `date_trunc('month', created_at AT TIME ZONE 'UTC')`).
- PostgreSQL does not auto-index foreign key columns; flag missing FK indexes on tables that undergo parent deletes or joins.
- `RESTRICT` cannot be deferred; `NO ACTION` can be deferred.
- Partitioned table `PRIMARY KEY` and `UNIQUE` constraints must include all partition key columns.

## Migration Lock Hazards

- `ALTER COLUMN TYPE` rewrites the table under `AccessExclusiveLock`.
- `ALTER COLUMN SET NOT NULL` scans the full table unless preceded by `ADD CONSTRAINT ... CHECK (col IS NOT NULL) NOT VALID`, then `VALIDATE CONSTRAINT` (`ShareUpdateExclusiveLock`), then `SET NOT NULL`, then drop the CHECK constraint.
- Non-concurrent `CREATE INDEX` acquires `ShareLock` and blocks writes. Use `CREATE INDEX CONCURRENTLY` (outside a transaction block; verify failed builds leave no `INVALID` index).
- `CREATE INDEX CONCURRENTLY` fails directly on partitioned parent tables: create `ON ONLY` parent, build concurrently on each child, then `ALTER INDEX ... ATTACH PARTITION`.
- `VACUUM FULL` takes `AccessExclusiveLock`; prefer `REINDEX CONCURRENTLY` for index bloat.
- `LIKE ... INCLUDING ALL` omits FKs, triggers, rules, grants, RLS policies, and publication membership.
- `DISABLE TRIGGER ALL` requires superuser for FK triggers (`DISABLE TRIGGER USER` affects user triggers only).
- Chunked deletes or updates inside `DO $$ LOOP ... END $$` run in one transaction (locks, WAL, and dead rows accumulate until commit). Batch across separate client transactions instead.

## Indexes and Query Anti-Patterns

- Composite B-tree order: equality columns first, then range/sort columns. Prefix `(a)` is redundant when `(a, b)` exists; `(a, b)` is not redundant with `(a, b, c)` if index-only scans rely on `(a, b)`.
- `jsonb_path_ops` GIN is 2 to 3x smaller than `jsonb_ops`, but supports `@>` only (not `?`).
- Flag `SELECT *`, `NOT IN (subquery)` (returns empty on any NULL; use `NOT EXISTS`), column casts in `WHERE` (`created_at::date = ...` defeats the index), high `OFFSET` (use keyset pagination), N+1 loops (use `= ANY($1::bigint[])`), and `(xmax = 0)` upsert hacks (use PG18+ `OLD`/`NEW` in `RETURNING`).
- Expression and partial indexes require matching expressions or predicates in query `WHERE` clauses.
- `work_mem` is per operation, not global; `shared_buffers` requires server restart.

## Transactions and Isolation

- `READ UNCOMMITTED` maps to `READ COMMITTED`.
- `READ COMMITTED` allows lost updates on read-then-write (fix with atomic `UPDATE`, `SELECT ... FOR UPDATE`, or higher isolation) and silently re-evaluates `WHERE` after lock wait.
- `REPEATABLE READ` still allows write skew.
- `SERIALIZABLE` (SSI) prevents write skew only when all participating transactions use `SERIALIZABLE`.
- Queue claiming uses `FOR UPDATE SKIP LOCKED`. Prevent deadlocks with consistent row lock ordering (`ORDER BY id FOR UPDATE`).
- Retry loops must handle SQLSTATE `40001` (`serialization_failure`) and `40P01` (`deadlock_detected`), retry the entire top-level transaction with bounded attempts and jittered backoff, and avoid external side effects before commit. PL/pgSQL `EXCEPTION` blocks roll back only a subtransaction and keep the same snapshot.

## Security and RLS

- `SECURITY DEFINER` functions must pin `search_path` with `pg_temp` explicitly last (for example `SET search_path = pg_catalog, pg_temp`).
- Table owners bypass RLS unless `ALTER TABLE ... FORCE ROW LEVEL SECURITY` is set; superusers and `BYPASSRLS` always bypass RLS.
- RLS enabled with zero policies denies all non-owner access.
- Multiple `PERMISSIVE` policies (default) combine with OR; use `RESTRICTIVE` for AND.
- `UPDATE` policies require both `USING` and `WITH CHECK`.
- Index columns referenced by RLS policies. Non-`LEAKPROOF` functions can leak row values through errors or side channels.
- Revoke `CREATE ON SCHEMA public FROM PUBLIC` and `ALL ON DATABASE ... FROM PUBLIC`. `ALTER DEFAULT PRIVILEGES` affects future objects only.
- Flag `trust` auth and PG18-deprecated `md5`; require `scram-sha-256`.
