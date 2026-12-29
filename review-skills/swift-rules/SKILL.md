---
name: swift-rules
description: SwiftUI sheet presentation and Swift Testing source-location traps. Use when reviewing Swift, SwiftUI, SwiftData, or iOS/Xcode code.
---

# Swift and iOS Review Rules

- In SwiftUI, flag any code that mutates an ancestor or sibling `.sheet` binding to present another modal while a child `.sheet` is active. UIKit drops overlapping presentations. Require storing the requested follow-up action in local state, closing the child sheet first, and running the follow-up callback inside `.sheet(..., onDismiss:)`.
- In Swift Testing helpers, verify that helpers accept `fileID: String = #fileID, filePath: String = #filePath, line: Int = #line, column: Int = #column` as direct default parameters and construct `SourceLocation(fileID: fileID, filePath: filePath, line: line, column: column)` inside the helper body. Flag `#line` nested inside a compound default argument expression because it evaluates at the helper declaration line.
