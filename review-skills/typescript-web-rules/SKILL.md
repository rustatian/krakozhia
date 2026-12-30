---
name: typescript-web-rules
description: Static review rules for TypeScript strictness, React 19, TanStack Query, Hono/Node backends, and Vitest or Playwright tests. Use when reviewing TypeScript or JavaScript code.
---

# TypeScript, React, and Node Review Rules

## TypeScript Strictness

- Flag `any`, unsafe double casts (`as unknown as T`), and non-null assertions (`!`) on external, DOM, or unvalidated data.
- Flag external JSON, HTTP payloads, route parameters, and environment variables parsed without schema validation (such as Zod).
- When `tsconfig.json` enables `erasableSyntaxOnly`, flag TypeScript `enum`, constructor parameter properties, and `namespace` blocks that emit runtime code.
- When `tsconfig.json` enables `exactOptionalPropertyTypes`, flag assigning explicit `undefined` to optional properties that do not include `undefined` in their type union.

## React 19 and Frontend

- Flag unstable `key` values such as array indices on reorderable, sortable, or filterable lists.
- Flag `useEffect` hooks that start fetches, timers, subscriptions, or event listeners without cleanup or an `AbortController`.
- Flag stale closures or missing dependencies in `useEffect`, `useMemo`, and `useCallback` hooks.
- Flag TanStack Query keys that omit parameters used inside `queryFn`, and flag mutations that leave related query caches stale without invalidation or cache updates.
- Flag `dangerouslySetInnerHTML`, unsanitized HTML injection, or unsafe `javascript:` URL sinks.
- Flag unhandled promise rejections in async event handlers and fire-and-forget calls.

## Hono and Node Backends

- Flag HTTP routes that read `param`, `query`, JSON bodies, or headers without validation and size bounds.
- Flag HTTP error responses that leak stack traces, SQL errors, filesystem paths, or secret values to clients.
- Flag string-interpolated or unparameterized SQL queries.
- Flag outbound `fetch` calls missing explicit timeouts or `AbortSignal` bounds.
- Flag servers, database pools, or background timers without graceful shutdown cleanup on `SIGTERM`/`SIGINT`.

## Vitest and Playwright Tests

- Flag arbitrary `setTimeout` or `waitForTimeout` sleeps instead of locator assertions, fake timers, or condition waits.
- Flag mock-only assertions that bypass real validation, serialization, or routing logic.
- Flag tests that mutate globals, environment variables, DOM state, or timers without restoring them in teardown.
