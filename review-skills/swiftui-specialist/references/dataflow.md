# Data Flow

Data flow determines which SwiftUI views invalidate and when. Use `@State` for view-local ownership, `@Observable` models for shared state with per-property tracking, and `Binding` for two-way child edits.

## Passing Data into Views

### Pass only the fields a view reads

SwiftUI compares value-type inputs field-by-field. Taking a whole struct invalidates the view on every unrelated field change. This rule applies to both top-level screens and subviews. Forwarding a field to a child view counts as reading it, so a parent view that takes multiple fields and forwards each to the appropriate subview is correctly factored rather than holding unread data.

Reference types compare by pointer identity, so the narrow-inputs rule matters primarily for value types. For `@Observable` classes, SwiftUI layers pointer-identity checks with property-level observation tracking during `body`.

```swift
// AVOID: invalidates on any User field change (bio, followerCount, etc.)
struct AvatarBadge: View {
    let user: User
    var body: some View { AsyncImage(url: user.avatarURL) }
}
// PREFER: invalidates only when avatarURL changes
struct AvatarBadge: View {
    let avatarURL: URL
    var body: some View { AsyncImage(url: avatarURL) }
}
```

### Avoid passing large value-type payloads through the view tree

Every parent body evaluation deep-compares large structs (decoded JSON, nested arrays, dictionaries). Do not pass them across views:

- Break the payload into small per-view structs when the tree consumes every field.
- Or store the payload inside an `@Observable` model (pointer comparison is cheap). Watch for whole-collection and whole-struct dependency traps described below.

## View-Local State with `@State`

Always mark `@State` properties `private`. In reviews, if a `@State` variable already specifies another access level, recommend `private` without changing it unprompted (to avoid breaking callers).

On aligned releases (iOS 17 / macOS 14 and later), the `@State` macro lazily defers its initializer expression (runs once) only when the getter is `private` or `fileprivate`. Without `private`, the initializer runs eagerly on every view value initialization, which heap-allocates and discards reference types on every pass.

```swift
// AVOID: StickerStore() runs on every StickerStoreView initialization
@State var store = StickerStore()
// PREFER: StickerStore() runs once
@State private var store = StickerStore()
```

## Model Objects with `@Observable`

Use `@Observable` instead of `ObservableObject` for per-property tracking instead of coarse `objectWillChange` broadcasts. `@Observable` is not supported on `actor` types.

Mark `@Observable` classes `@MainActor` unless the project enables Main Actor default actor isolation (`SWIFT_DEFAULT_ACTOR_ISOLATION`). Views read models on the main actor; without `@MainActor`, background writes can race with reads and trigger Swift 6 strict concurrency diagnostics. Hop back with `await MainActor.run { ... }`.

```swift
@MainActor
@Observable
final class OrderModel {
    var status: DeliveryStatus = .placed
}
```

### Make stored property types `Equatable`

The `@Observable` macro emits an equality check directly into the generated setter (so it works on older OS releases without runtime support) and skips invalidation when the new value equals the old value. This requires the property type (and any collection element type in `Array`, `Set`, or `Dictionary`) to conform to `Equatable`, and matters most for high-frequency writes such as polling, streaming updates, or timers.

```swift
// PREFER: Equatable lets @Observable skip redundant invalidations (including in [Ingredient])
enum DeliveryStatus: Equatable { case placed, preparing, shipped, delivered }
struct Ingredient: Equatable, Identifiable { var name: String; var quantity: Double }
```

### Respect per-property dependency granularity

Observation tracks each stored **property**, not fields inside a struct or elements inside a collection (`Array`, `Dictionary`, `Set`). Reading any field of a stored struct or any element of a stored collection subscribes the view to the entire property.

**Cache derived values.** A computed property still records transitive dependencies on every stored property its body reads. Store derived values and update them in `didSet` (or mutating methods).

```swift
// AVOID: computed property still reads `users`, so every array edit invalidates readers
var currentUser: User? { users.first { $0.id == currentUserID } }

// PREFER: cache in a stored property updated in didSet
@MainActor @Observable final class AppState {
    var users: [User] = [] { didSet { recomputeCurrentUser() } }
    var currentUserID: User.ID? { didSet { recomputeCurrentUser() } }
    private(set) var currentUser: User?
    private func recomputeCurrentUser() { currentUser = users.first { $0.id == currentUserID } }
}
```

**Extract smaller models.** When many independent views share a subset of data, move that subset into a separate `@Observable` model to isolate invalidation.

**Multiple narrow reads are fine.** Do not split a view just because it reads several individual properties from one `@Observable` model; tracking already scopes invalidation to those properties.

### Pass collection elements directly to row views

The list view holding `ForEach` legitimately depends on the collection (for inserts, removes, and reorders). Row views must not reach back into the model by index or key, or every row depends on the whole collection.

```swift
// AVOID: every row reads state.users and invalidates on any edit to any user
ForEach(state.users.indices, id: \.self) { index in UserRow(state: state, index: index) }

// PREFER (single-field row): pass only the needed value
ForEach(state.users) { user in UserRow(name: user.name) }
```

For **multi-field rows**, make each element a persisted `@Observable` class stored in `state.users` and mutated in place. Pass the element instance (`UserRow(user: user)`). Never allocate fresh `@Observable` instances during reads, or pointer inequality invalidates every row.

```swift
@MainActor @Observable final class User: Identifiable {
    let id: UUID; var name: String; var email: String
    init(id: UUID = UUID(), name: String, email: String) {
        self.id = id; self.name = name; self.email = email
    }
}
```

### Flatten struct fields onto `@Observable` models

Reading `session.user.name` subscribes to all of `session.user`. Mutating any field of a stored struct OR replacing it with a new struct value invalidates every view that read any field of that struct. Expose fields as separate stored properties so unrelated field edits do not invalidate readers. If you must round-trip the struct for encoding or server payloads, keep `var user: User` alongside the flattened properties and sync them in `didSet`.

```swift
// AVOID: editing preferences invalidates views reading session.user.name
@MainActor @Observable final class UserSession { var user: User }

// PREFER: each property tracks independently
@MainActor @Observable final class UserSession {
    var userName: String
    var userEmail: String
    var preferences: Preferences
}
```

## Side Effects with `.onChange(of:)`

Reading an `@Environment`, `@Binding`, or `@Observable` property solely inside `.onChange(of:)` still subscribes the view's `body` to that dependency. Extract the dependency and `.onChange(of:)` into a dedicated `ViewModifier` when both conditions hold:

- The dependency is read only for the side effect, not for rendering.
- The enclosing view's `body` is expensive to re-evaluate.

Do **not** extract when the dependency is also rendered in `body`, or when `body` is trivial.

```swift
// AVOID: ContentView re-evaluates its ScrollView whenever counter changes
struct ContentView: View {
    @State private var model = Model()
    @Environment(\.counter) private var counter
    var body: some View {
        ScrollView { /* expensive */ }
            .onChange(of: counter) { model.counter = counter }
    }
}

// PREFER: only CounterSyncModifier re-runs when counter changes
struct CounterSyncModifier: ViewModifier {
    let model: Model
    @Environment(\.counter) private var counter
    func body(content: Content) -> some View {
        content.onChange(of: counter) { model.counter = counter }
    }
}
extension View {
    func counterSync(model: Model) -> some View { modifier(CounterSyncModifier(model: model)) }
}
```

The same `ViewModifier` pattern applies to `@Binding`, `@Observable` properties, and combinations of dependencies.

## KeyPath Bindings, Not Closure Bindings

Prefer `@Bindable` with KeyPath bindings and labeled subscripts over `Binding(get:set:)` closures. Closures allocate on every `body` evaluation and can break comparison, triggering unnecessary invalidations.

```swift
@MainActor @Observable final class ScoreboardModel {
    private(set) var scores: [String: Int] = [:]
    let players = ["Alice", "Bob", "Carol"]
    subscript(scoreFor player: String) -> Int {
        get { scores[player, default: 0] }
        set { scores[player] = newValue }
    }
}

// AVOID: closure allocation per body pass
let bad = Binding(get: { model[scoreFor: player] }, set: { model[scoreFor: player] = $0 })
PlayerScoreRow(player: player, score: bad)

// PREFER: KeyPath projection through labeled subscript
@Bindable var model = model
PlayerScoreRow(player: player, score: $model[scoreFor: player])
```

Do not add a marker-enum subscript for argument-less projections. Use a computed property instead:

```swift
// AVOID: subscript(playback _: PlaybackProjection) -> Bool
// PREFER:
extension PlayerModel {
    var isPlaying: Bool {
        get { rate > 0 }
        set { rate = newValue ? 1 : 0 }
    }
}
// Usage: @Bindable var model = model; Toggle("Play", isOn: $model.isPlaying)
```

For custom `EnvironmentValues`, `Transaction`, `ContainerValues`, and `FocusedValues` using `@Entry`, check the default expression first for fresh allocations or captured runtime values. Report manual `EnvironmentKey`, `ContainerValuesKey`, or `FocusedValueKey` implementations with `get`/`set` as a top-line review finding rather than an optional aside; see `environment.md` for details.
