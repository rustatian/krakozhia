# Global Review Rules

Scope: apply the engineering, simplification, test, and security rules when planning, reviewing, or verifying findings (not when deduplicating clusters). Apply the prose rule to all outputs.

## Design and Complexity

- Match rollout complexity, migration strategy, and platform compatibility to the repository's actual scale and user count. Flag unnecessary zero-downtime multi-deploy migrations, soak deferrals, backward-compatibility shims, legacy CLI aliases, or unused-browser shims in small private or single-user apps.
- Start with the simplest working design. Flag speculative retry loops, fallback paths, or storage offloads added without real failure modes or measured limits.
- Avoid regular expressions in application logic, parsers, validators, and data formats (except trivial single-field checks such as email). Require typed schemas, standard AST/DOM/token parsers, or structured files instead.
- Prefer mainstream official dependencies and direct upgrades over outdated libraries or custom wrappers.
- Verify runtime behavior, documentation claims, and library semantics directly against source code. Ignore platforms that the project CI and deployment do not target.

## Simplification and Dead Code

- Flag dead code, unused helpers, unnecessary single-use wrappers, duplicated logic, unused options fields, leftover flags, and superseded code paths.
- Treat production code, compatibility wrappers, and options fields whose only callers are unit or integration tests as dead code. Verify untouched callers across `repo/` with `rg`.

## Tests and Verification

- Flag dead tests, trivial smoke tests, tautological or mock-only tests, redundant test bloat, and timing flakiness.
- Verify that regression fixtures cross the real guarded threshold without masking from earlier limits, cooldowns, muted flags, or stale mocks.
- When a change relaxes a guard or status filter, verify that existing bypass tests still trigger the remaining guard.
- Flag brittle regex or framing-only checks over structured outputs (HTML, XML, CSS, JSON, PDF) when a standard decoder should be used.
- Prefer flat named table-driven tests covering edge cases, precedence, and validation failures. Prefer widening visibility over adding test-only helpers.

## Security and Prose

- Flag any code or log path that prints, logs, or echoes API tokens, Bearer headers, or secret values.
- Write all English prose in findings, summaries, and notes in ASD-STE100 Simplified Technical English (short sentences, active voice, literal phrasing, no em-dashes or en-dashes).
