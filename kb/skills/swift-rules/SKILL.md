---
name: swift-rules
description: Use when planning, writing, editing, testing, reviewing, or releasing Swift, SwiftUI, SwiftData, or iOS/Xcode code, or before dispatching a Swift subagent.
---

# Swift and iOS Rules

## Task-Specific Skill Loading

Read the applicable `SKILL.md` and `references/*.md` files below before writing, editing, testing, or reviewing Swift or Xcode files, and pass those exact paths to `invoke_subagent` and `run_workflow` agents:

| Task scope | Required skills and key references |
| --- | --- |
| Any Swift or SwiftUI code | `~/.agents/skills/xcode-skills/swiftui-specialist/SKILL.md` (matching `references/{structure,dataflow,environment,modifiers,foreach,localization,animations,soft-deprecation,soft-deprecated-apis}.md`) |
| Layout, window sizing, safe areas, orientation, `UIScreen`, idiom | `~/.agents/skills/xcode-skills/app-resizability/SKILL.md` (matching `references/{uiscreen-task,orientation-task,scene-lifecycle-task,safe-area-task,idiom-task}.md`) |
| SDK 27 APIs or `@State`/`@ContentBuilder` compiler errors | `~/.agents/skills/xcode-skills/swiftui-whats-new-27/SKILL.md` (matching `references/{state-macro,content-builder,reorderable,swipe-actions,item-binding,async-image,toolbar}.md`) |
| Async/await, actors, tasks, caches, `Sendable` | `~/.agents/skills/swift-concurrency-pro/SKILL.md` (matching `references/{hotspots,new-features,actors,structured,unstructured,cancellation,async-streams,bridging,interop,bug-patterns,diagnostics,testing}.md`) |
| SwiftData models, predicates, migrations | `~/.agents/skills/swiftdata-pro/SKILL.md` (matching `references/{core-rules,predicates,indexing,cloudkit,class-inheritance}.md`) |
| Unit or integration tests (Swift Testing, XCTest) | `~/.agents/skills/xcode-skills/modernize-tests/SKILL.md` |
| Profiling and hangs triage | `~/.agents/skills/xcode-skills/xctrace/SKILL.md` (`references/{xctrace-overview,xctrace-hangs-triage}.md`) |

## Swift, SwiftUI, and Testing Rules

- In SwiftUI, never mutate an ancestor or sibling `.sheet` binding to present another modal while a child `.sheet` is active because UIKit drops overlapping presentations. Store the requested follow-up action in local state, close the child sheet first, and run the follow-up callback inside `.sheet(..., onDismiss:)`.
- Do not add new `#_sourceLocation` usages in Swift Testing helpers. Accept `fileID: String = #fileID, filePath: String = #filePath, line: Int = #line, column: Int = #column` as direct default parameters and construct `SourceLocation(fileID: fileID, filePath: filePath, line: line, column: column)` inside the helper body (never nest `#line` inside a compound default argument expression, which evaluates at the helper declaration line). Leave existing `#_sourceLocation` usages unchanged unless asked.

## Release Rules

- In `jak-tam-to-slowo`, push an SSH-signed annotated SemVer tag (`git tag -s vX.Y.Z -m "vX.Y.Z: <short STE summary>"` and `git push origin vX.Y.Z`) on `main` after every merged PR. Use minor bumps for `feat` and patch bumps for `fix`.
- In `reflection_read`, release via Git tagging to TestFlight.
