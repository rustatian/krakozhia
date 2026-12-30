---
name: swiftui-specialist
description: "Static review rules for SwiftUI performance and correctness: @Observable, animation, ForEach and List identity, Environment, unnecessary view updates, and soft-deprecated APIs. Use when reviewing SwiftUI code."
---
This guidance is based on Apple's SwiftUI documentation (Xcode 27.3). Use these references as authoritative standards when reviewing SwiftUI code.

# References
- `references/structure.md`: Review view hierarchy with multiple sections (header/list/footer, content + counter, and similar). Covers separate `View` structs vs. computed properties, `init` costs, and the single-child `Group` anti-pattern.
- `references/dataflow.md`: Review how data is passed to and stored in views (`@State`, `@Binding`, or `@Observable` models instead of `ObservableObject`). Covers narrow value-type inputs, `@MainActor` and `Equatable` requirements on `@Observable` models, per-property observation tracking and granularity traps, passing collection elements to row views, isolating `.onChange` side effects, `@Entry` checks, and KeyPath vs. closure bindings.
- `references/environment.md`: Review `@Environment`, `EnvironmentKey`, `EnvironmentValues`, and `FocusedValue` usage, including `@Entry` compiler warnings ("Storing a closure in '@Entry var ...' may invalidate dependents on every update because closures may not be comparable" and "Storing a class type in '@Entry var ...' may invalidate dependents on every update because the default value is reallocated on every access."). Covers unstable defaults, framework-key exclusions, closure traps, and high-frequency updates.
- `references/modifiers.md`: Review conditional view modifiers. Covers ternary expressions over `if`/`else` `@ViewBuilder` branches and `AnyShapeStyle` (preferred, unlike `AnyView`) when branches produce different `ShapeStyle` types.
- `references/localization.md`: Review user-facing text (`Text`, `Button`, `Label`, navigation/toolbar titles, alerts) and types that carry localizable strings. Covers `LocalizedStringKey`, `LocalizedStringResource` vs. `String` on non-view types, `bundle: #bundle` for packages and frameworks, format styles for dates/numbers/currencies/lists, `.leading`/`.trailing` for RTL, runtime case transforms, and translator comments for interpolated strings.
- `references/animations.md`: Review custom `Animatable` types.
- `references/foreach.md`: Review `ForEach` and similar data-driven initializers (`List`, `Table`, `OutlineGroup`). Covers stable identity requirements, index/transient/content-derived ID anti-patterns, and unary vs. multi row structure in `List`.
- `references/soft-deprecation.md`: Review soft-deprecated APIs on changed lines and check when to migrate.
- `references/soft-deprecated-apis.md`: Searchable list of soft-deprecated SwiftUI APIs and their replacements.
