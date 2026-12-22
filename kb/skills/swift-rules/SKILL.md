---
name: swift-rules
description: Swift, SwiftUI, Xcode review skills, and iOS tag-based release rules. Use when writing, reviewing, or releasing Swift or iOS apps.
---

# Swift and iOS Rules

- In SwiftUI, never mutate an ancestor or sibling `.sheet` binding to present another modal while a child `.sheet` is active because UIKit drops overlapping presentations. Store the requested follow-up action in local state, close the child sheet first, and run the follow-up callback inside `.sheet(..., onDismiss:)`.
- During Swift and iOS reviews, apply `swiftui-pro`, `swift-concurrency-pro`, `swiftdata-pro`, `swift-testing-pro`, and the applicable Xcode skills (`swiftui-specialist`, `swiftui-whats-new-27`, `modernize-tests`, `app-resizability`, `audit-xcode-security-settings`, `device-interaction`, `xctrace`).
- Validate findings on real code paths, fix defects locally, and report remaining items with trigger, likelihood, and cost.
- In `jak-tam-to-slowo`, push an SSH-signed annotated SemVer tag (`git tag -s vX.Y.Z -m "vX.Y.Z: <short STE summary>"` and `git push origin vX.Y.Z`) on `main` after every merged PR. Use minor bumps for `feat` and patch bumps for `fix`.
- In `reflection_read`, release via Git tagging to TestFlight.
