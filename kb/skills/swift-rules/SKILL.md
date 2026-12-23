---
name: swift-rules
description: Use when planning, writing, editing, testing, reviewing, or releasing Swift, SwiftUI, SwiftData, or iOS/Xcode code, or before dispatching a Swift subagent.
---

# Swift and iOS Rules

## Mandatory Skill Loading

Violating the letter of these rules violates their spirit. Before writing, editing, testing, or reviewing any `.swift` file, `.xcconfig`, or Xcode project file, read every applicable `SKILL.md` and its task-relevant `references/*.md` files below (expand `~` to `$HOME` for file-reading tools).

No exceptions:
- Do not defer skill reads until code review.
- Do not skip skill reads for small fixes, review revisions, or follow-up edits.
- After context compaction, re-read every applicable skill before editing Swift code.
- When dispatching a subagent (`invoke_subagent`) to write, fix, or review Swift or Xcode code, paste the exact `~/.agents/skills/.../SKILL.md` and `references/*.md` paths into its prompt and instruct it to read them first.

| Task scope | Required skills and key references |
| --- | --- |
| Any Swift or SwiftUI code | `~/.agents/skills/swiftui-pro/SKILL.md` (always check `references/swift.md` and `references/hygiene.md`; add matching `references/{api,views,data,navigation,accessibility,resizability,localization,design,performance}.md`), `~/.agents/skills/xcode-skills/swiftui-specialist/SKILL.md` (matching `references/{structure,dataflow,environment,modifiers,foreach,localization,animations,soft-deprecation,soft-deprecated-apis}.md`) |
| Layout, window sizing, safe areas, orientation, `UIScreen`, idiom | `~/.agents/skills/xcode-skills/app-resizability/SKILL.md` (matching `references/{uiscreen-task,orientation-task,scene-lifecycle-task,safe-area-task,idiom-task}.md`) |
| SDK 27 APIs or `@State`/`@ContentBuilder` compiler errors | `~/.agents/skills/xcode-skills/swiftui-whats-new-27/SKILL.md` (matching `references/{state-macro,content-builder,reorderable,swipe-actions,item-binding,async-image,toolbar}.md`) |
| Async/await, actors, tasks, caches, `Sendable` | `~/.agents/skills/swift-concurrency-pro/SKILL.md` (matching `references/{hotspots,new-features,actors,structured,unstructured,cancellation,async-streams,bridging,interop,bug-patterns,diagnostics,testing}.md`) |
| SwiftData models, predicates, migrations | `~/.agents/skills/swiftdata-pro/SKILL.md` (matching `references/{core-rules,predicates,indexing,cloudkit,class-inheritance}.md`) |
| Unit or integration tests (Swift Testing, XCTest) | `~/.agents/skills/swift-testing-pro/SKILL.md` (`references/core-rules.md`, `references/writing-better-tests.md`, `references/async-tests.md`, plus `new-features.md` or `migrating-from-xctest.md` as needed), `~/.agents/skills/xcode-skills/modernize-tests/SKILL.md` |
| Simulator or device UI verification | `~/.agents/skills/xcode-skills/device-interaction/SKILL.md` (subagent skill) |
| Xcode security settings or profiling | `~/.agents/skills/xcode-skills/audit-xcode-security-settings/SKILL.md`, `~/.agents/skills/xcode-skills/xctrace/SKILL.md` (`references/{xctrace-overview,xctrace-hangs-triage}.md`) |

## Swift, SwiftUI, and Testing Rules

- In SwiftUI, never mutate an ancestor or sibling `.sheet` binding to present another modal while a child `.sheet` is active because UIKit drops overlapping presentations. Store the requested follow-up action in local state, close the child sheet first, and run the follow-up callback inside `.sheet(..., onDismiss:)`.
- When `swift-testing-pro` and `xcode-skills/modernize-tests` conflict on test helper source locations, follow `modernize-tests`: do not add new `#_sourceLocation` usages. Accept `fileID: String = #fileID, filePath: String = #filePath, line: Int = #line, column: Int = #column` as direct default parameters and construct `SourceLocation(fileID: fileID, filePath: filePath, line: line, column: column)` inside the helper body (never nest `#line` inside a compound default argument expression, which evaluates at the helper declaration line). Leave existing `#_sourceLocation` usages unchanged unless asked.
- Validate findings on real code paths, fix defects locally, and report remaining items with trigger, likelihood, and cost.

## Release Rules

- In `jak-tam-to-slowo`, push an SSH-signed annotated SemVer tag (`git tag -s vX.Y.Z -m "vX.Y.Z: <short STE summary>"` and `git push origin vX.Y.Z`) on `main` after every merged PR. Use minor bumps for `feat` and patch bumps for `fix`.
- In `reflection_read`, release via Git tagging to TestFlight.
