# Environment Performance

These rules apply to both `EnvironmentValues` / `@Environment` and `FocusedValues` / `@FocusedValue`.

## How Environment Comparison Works

When an environment value propagates, SwiftUI compares the old and new values to decide which readers invalidate:

- **Structs compare field-by-field.** `Equatable` is a fast path, not a requirement.
- **Classes compare by identity.** Two references to the same instance match; a new instance does not.
- **Closures cannot be compared reliably.** SwiftUI treats each re-read as changed and invalidates every reader in the subtree.
- **Every write propagates to the whole subtree.** Readers re-read their keys on any ancestor write. A fallback reader re-evaluates its default expression on every pass.

## Defining Custom Keys with `@Entry`

Use `@Entry` for custom `EnvironmentValues`, `Transaction`, `ContainerValues`, and `FocusedValues` keys (requires iOS 18 / macOS 15 / Xcode 16). In reviews, report manual `EnvironmentKey`, `ContainerValuesKey`, or `FocusedValueKey` conformances with `get`/`set` properties as a top-line finding (add a one-line availability note if the target is unspecified). Show the refactored snippet; do not rewrite unprompted during a review.

`FocusedValues` entries default to `nil` and must use an `Optional` type with no initializer. Every `@Entry` default (including on `Transaction`, `ContainerValues`, and `FocusedValues`) must satisfy the stability rule below.

```swift
extension EnvironmentValues {
    @Entry var themeName = "default"
}
extension Transaction {
    @Entry var isBatchUpdate = false
}
extension ContainerValues {
    @Entry var sectionID = "main"
}
extension FocusedValues {
    @Entry var selectedDocumentID: UUID?
}
```

## Closures in the Environment

Compiler warning: `"Storing a closure in '@Entry var ...' may invalidate dependents on every update because closures may not be comparable"`

Check whether the key is framework-provided first. Framework action types (`OpenURLAction`, `DismissAction`, `RefreshAction`) pair with framework keys (`\.openURL`, `\.dismiss`, `\.refresh`) and are intended to wrap closures. Skip this rule for framework keys.

Never store closures or function values in custom environment keys or `FocusedValueKey`. This rule is unconditional: even non-capturing no-ops are disallowed because comparison heuristics vary with optimization level, signature, and captures, and future writers can add captures.

These attempts do **not** fix the problem:

- Wrapping a closure as a stored property on a struct. Comparison still fails.
- Hoisting a closure to a `private let` on a `View` struct. SwiftUI re-instantiates `View` structs freely, and even hoisted closures can compare unequal under some compiler optimization levels.

Mark `@Observable` models in the fixes below `@MainActor` unless the project enables Main Actor default actor isolation (`SWIFT_DEFAULT_ACTOR_ISOLATION`). Apply the same patterns to `FocusedValues` / `@FocusedValue`.

### Closure with no captures

```swift
// AVOID
extension EnvironmentValues {
    @Entry var submitAction: (String) -> Void = { _ in }
}
// PREFER Option A (stateless, self-contained): struct with callAsFunction
struct SubmitAction {
    func callAsFunction(_ draft: String) { print("Submit: \(draft)") }
}
extension EnvironmentValues {
    @Entry var submitAction = SubmitAction()
}
// PREFER Option B (shared state or related actions): @Observable model
@MainActor @Observable final class FormHandler {
    func submit(_ draft: String) { print("Submit: \(draft)") }
}
```

Inject Option A with `.environment(\.submitAction, SubmitAction())` and call `submit("hello")`. Inject Option B from `@State private var handler = FormHandler()` with `.environment(handler)` and read `@Environment(FormHandler.self)`.

### Closure with captures

```swift
// Option A (small, view-local state): store captures as properties; pick optionality per context
struct SubmitAction {
    var draft: String
    func callAsFunction() { print("Submit: \(draft)") }
}
extension EnvironmentValues {
    @Entry var submitAction: SubmitAction?
}
// Option B (shared or externally mutated state): move captures into @Observable
@MainActor @Observable final class FormHandler {
    var draft = "hello"
    func submit() { print("Submit: \(draft)") }
}
```

### Generic handler with different implementations

Use Option A (protocol + concrete structs) when handler kinds are independent and open to extension. Use `callAsFunction` to keep closure call-site syntax, or a named method (`handleURL(_:)`, `onAppear()`) when clearer. Use Option B (one `@Observable` model) when the handler set is closed and shares state; it avoids the existential.

```swift
// Option A: protocol + concrete types
protocol AppearanceHandler { func callAsFunction() }
struct FormAppearanceHandler: AppearanceHandler {
    let tracker: MetricsTracker; let name: String
    func callAsFunction() { tracker.trackForm(name: name) }
}
extension EnvironmentValues {
    @Entry var appearanceHandler: AppearanceHandler?
}
// Option B: unified @Observable model
@MainActor @Observable final class MetricsModel {
    private let tracker = MetricsTracker()
    var formName = "Form1"; var cartItemCount = 0
    func trackFormAppearance() { tracker.trackForm(name: formName) }
    func trackCartAppearance() { tracker.trackCart(itemCount: cartItemCount) }
}
```

## Rapidly Updating Environment Values

Every environment update incurs comparison cost for every view reading **any** key in the subtree. Do not place high-frequency values into `@Entry` or `.environment(\.key, value)`. Watch for:

- Scroll offset (`scrollPosition`, `onScrollGeometryChange`)
- Window or container size (`GeometryReader`, `onGeometryChange`)
- Drag translation or location (`DragGesture().onChanged`)
- Per-frame animation progress (`TimelineView`, `CADisplayLink`)
- Timer-driven state (`.timer` publisher, `Timer`)
- Pointer, cursor, or hover location

Store them in an `@Observable` model and expose coarsened boolean thresholds instead of raw values:

```swift
// AVOID: raw CGFloat written into environment on every resize pixel
extension EnvironmentValues { @Entry var windowWidth: CGFloat = 0 }

// PREFER: coarsened threshold on @Observable; views invalidate only when isWide flips
@MainActor @Observable final class ViewportModel {
    var width: CGFloat = 0 { didSet { isWide = width > 600 } }
    private(set) var isWide = false
}
```

Feed `viewport.width` via `.onGeometryChange(for: CGFloat.self) { $0.size.width } action: { viewport.width = $0 }`.

For scroll-dependent list rows, ask what granularity the view actually reads rather than only whether an `@Observable` holds the value:

- Reading a raw `offset` on `@Observable` still invalidates every visible row per frame.
- Reading a shared `Set<Int>` of visible indices fires on boundary crosses, but invalidates every row that reads the set.
- Give each row its own persisted `@Observable` item model (`item.isVisible`) injected via `.environment(item)` for O(1) invalidation (enter and leave only).

```swift
@MainActor @Observable final class ItemModel: Identifiable {
    let index: Int
    var isVisible = false
    init(index: Int) { self.index = index }
}
```

For purely visual scroll effects (opacity, scale, rotation), prefer `scrollTransition` or `visualEffect(in:)` to skip body evaluation entirely. Use `@Observable` with coarsening when scroll state drives non-rendering logic (model updates, prefetches, network calls, or sibling state).

## Unstable Environment Default Values

Compiler warning: `"Storing a class type in '@Entry var ...' may invalidate dependents on every update because the default value is reallocated on every access."`

`@Entry` wraps every default expression in a computed getter (so defaults do not need to be `Sendable`). Manual `static var defaultValue: T { ... }` behaves the same way. Any fallback read re-evaluates the getter, so reference types (new pointer per call) and non-deterministic value expressions (`Date()`, `UUID()`, random values, or structs whose properties allocate a fresh class instance) invalidate readers on every unrelated environment write.

Distinguish **live** vs **latent** issues in reviews: invalidation fires only when a reader falls back to the default. If every reader has an upstream `.environment(...)` injection, the issue is latent (a regression guard, lower urgency).

These attempts do **not** fix or improve the code:

- **Conforming an unstable type to `Equatable`.** It hides the invalidation symptom while the initializer still runs on every read. Separate fallback readers receive distinct instances, so observation changes on one reader do not propagate to the other.
- **Defensively memoizing already-stable defaults.** Do not recommend `static let` wrappers, `Optional` wraps, regression-guard rewrites, or `Equatable` "for safety" on already-stable defaults. Such refactors are noise. Test: *"Does this default expression return a different result between calls?"* Leave these two common shapes alone without `Equatable`: (1) a struct field holding a class reference from a stable source (module-level `let`, `static let`, or caller-held injected instance), and (2) an inline struct constructed with deterministic arguments (no-payload enum cases, `nil`, literals, or stable references). Contrast with an unstable struct whose stored property allocates inline (`struct RequestContext { let logger = Logger(); let retryBudget = 3 }`), which allocates a fresh class instance on every fallback read.

### Fixes (check for sentinels first)

Check how readers use the value before picking a fix, then recommend one concrete option based on that usage instead of listing Options A, B, and C as parallel choices. If readers test for magic "empty" values (`id.isEmpty`, `count == 0`, `== .none`, `=== sentinelInstance`, or compare against the same default `@Entry` constructs), choose **Option C** and switch readers to `if let`. Options A and B fix invalidation but keep the sentinel anti-pattern.

- **Option A (`static let` backing):** Keep `@Entry` when readers always need a real value and the expression is short.
- **Option B (manual `EnvironmentKey`):** Use `static let defaultValue` (never `static var`) when the default is complex or shared across sites.
- **Option C (`Optional` default `nil`):** Use when absence is a valid state or readers check sentinels.

```swift
// Option A: @Entry backed by static let
extension EnvironmentValues {
    @Entry var model = _defaultModel
    private static let _defaultModel = Model()
}
// Option B: manual EnvironmentKey with stored static let
private struct ModelKey: EnvironmentKey { static let defaultValue = Model() }
extension EnvironmentValues {
    var model: Model { get { self[ModelKey.self] } set { self[ModelKey.self] = newValue } }
}
// Option C: optional default (replaces sentinel checks like `session.documentId.isEmpty`)
extension EnvironmentValues {
    @Entry var editingSession: EditingSession?
}
// Reader: `if let session { Text(session.documentId) } else { Text("No document open") }`
```

## Unused `@Environment` Reads

Check every `@Environment` and `@FocusedValue` property for references in `body`, via `_propertyName`, or through computed properties and methods called by `body`. Delete unreferenced declarations:

- **KeyPath form (`@Environment(\.key)`, `@FocusedValue(\.key)`):** active performance fix. Ancestor writes to `\.key` invalidate the view even when unread.
- **Type form (`@Environment(Model.self)`):** dead-code cleanup. Observation tracks per property, so an unread model causes no invalidation unless its entry has an unstable default.

```swift
// AVOID: subscribes to \.theme without reading it
struct BadgeView: View {
    @Environment(\.theme) private var theme
    let label: String
    var body: some View { Text(label) }
}
// PREFER: remove the unused declaration
struct BadgeView: View {
    let label: String
    var body: some View { Text(label) }
}
```
