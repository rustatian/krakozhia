# Soft-Deprecated APIs

SwiftUI marks soft-deprecated APIs with `deprecated: 100000.0` in SDK headers. That placeholder suppresses compiler warnings while signaling that new code should use the replacement API.

## Scope in Code Review

Flag soft-deprecated APIs only on lines added or modified in the reviewed diff. Do not report soft-deprecated APIs in untouched views or unchanged base-branch code. Treat findings as low-severity informational notes because soft-deprecated APIs still compile and run.

## Lookup

Check `references/soft-deprecated-apis.md` for known soft-deprecated SwiftUI APIs and their modern replacements. Do not rely on memory alone when flagging an API or suggesting its replacement. When reviewing code targeting an SDK newer than the header version in `soft-deprecated-apis.md`, check `@available` in the SDK headers for `deprecated: 100000.0` because the table may be incomplete.
