# ForEach

`ForEach` matches elements across body evaluations by identity. Identity must be **stable** (same element keeps the same id when moved) and **unique** (no duplicates in one `ForEach`). Stable identity preserves `@State`, focus, selection, and scroll position, animates inserts/removes/moves, and reuses existing row subtrees.

## Scope

These rules apply to any API taking a `RandomAccessCollection` plus an `id:` key path (or `Identifiable` elements) that behaves like `ForEach`:

- `List(_:id:rowContent:)`, `List(_:rowContent:)`, `List(_:id:selection:rowContent:)`
- `Table(_:)`, `Table(_:selection:)`, and `id:` overloads
- `OutlineGroup(_:id:children:content:)` and `List(_:children:rowContent:)`
- `Picker(_:selection:content:)` and `DisclosureGroup` when paired with `ForEach`

## Avoid Collection Indices as Identity

Indices identify positions, not elements. Reordering, inserting, or filtering remaps ids and breaks state and animations. Watch for `.indices`, `\.offset`, and `id: \.self` on non-identity values.

```swift
// AVOID: position used as identity
ForEach(items.indices, id: \.self) { index in ItemRow(item: items[index]) }
ForEach(items.enumerated(), id: \.offset) { index, item in ItemRow(number: index + 1, item: item) }

// PREFER: element identity; use .enumerated() only to pass position as data
ForEach(items, id: \.id) { item in ItemRow(item: item) }
ForEach(items.enumerated(), id: \.element.id) { index, item in
    ItemRow(number: index + 1, item: item)
}
```

On Swift 6.1+, `enumerated()` conditionally conforms to `Collection`, `BidirectionalCollection`, and `RandomAccessCollection`, so pass `items.enumerated()` directly without `Array(...)` to avoid an eager copy on every body evaluation (older toolchains still require `Array(...)`).

## Do Not Create New IDs in `body`

`let id = UUID()` is safe only in durable storage (`@State`, `@Observable`, or a database). Constructing values inside `body` generates fresh ids on every evaluation and replaces the whole collection.

```swift
// AVOID: Item(title:) creates a new UUID on every body pass
ForEach(titles.map { Item(title: $0) }) { item in Text(item.title) }

// PREFER: natural immutable key (let url: URL; var id: URL { url }) or UUID stored in model
@MainActor @Observable final class ItemStore {
    var items: [Item] = []
    func add(title: String) { items.append(Item(id: UUID(), title: title)) }
}
```

## Prefer `Identifiable` Conformance

Conform types with natural identity to `Identifiable` so callers write `ForEach(items)` and interoperate with `List`, `sheet(item:)`, `confirmationDialog(..., presenting:)`, and navigation values. Use explicit `id: \.serverID` when you do not own the type or identity lives elsewhere. Do not add `Identifiable` to types with no meaningful identity.

## Keep the ID Cheap to Hash

`ForEach` hashes and compares every id on each diff. Avoid `id: \.self` on large `Hashable` structs or returning the whole struct from `id`. Use small primitives (`UUID`, `Int`, short `String` key, `URL`). Keep any existing `Hashable` conformance on the type (it may serve selection, sets, dictionaries, or navigation); change only the `id`.

```swift
// AVOID: hashes every field (title, body, tags, author) per diff
ForEach(articles, id: \.self) { article in ArticleRow(article: article) }
// PREFER: hashes only UUID
ForEach(articles) { article in ArticleRow(article: article) }
```

## Identity Must Outlive the View

Never derive `id` from a mutable property. Editing the property changes the id, destroying the row and dropping focus, selection, and `@State`. Test: *"If I edit this element in place, does its id change?"*

```swift
// AVOID: renaming title drops TextField focus on every keystroke
struct Item: Identifiable { var id: String { title }; var title: String }
// PREFER: id is independent of mutable fields
struct Item: Identifiable { let id: UUID; var title: String }
```

## Do Not Sort or Filter Inline in `ForEach`

Non-trivial `filter`, `sorted`, rebuilding `map`, grouping, or deduplication inside `ForEach(...)` re-runs on every invalidation, even unrelated ones. Cache the derived collection on an `@Observable` model (updated in `didSet` or mutating methods) or in `@State` updated via `onChange(of:)` for view-local filters. Cheap inline transforms (`prefix(n)`, small slices, reading a prepared array, trivial map to a struct) are fine.

```swift
// AVOID: filters and sorts on every body pass
ForEach(items.filter { $0.title.localizedCaseInsensitiveContains(searchText) }.sorted { $0.title < $1.title }) {
    ItemRow(item: $0)
}
// PREFER: read a precomputed array updated only when inputs change
@MainActor @Observable final class ItemListModel {
    var items: [Item] = [] { didSet { recompute() } }
    var searchText = "" { didSet { recompute() } }
    private(set) var visibleItems: [Item] = []
    private func recompute() {
        visibleItems = items
            .filter { $0.title.localizedCaseInsensitiveContains(searchText) }
            .sorted { $0.title < $1.title }
    }
}
```

## Prefer Unary Row Views in `List`

A view is **unary** when `body` produces exactly one top-level view (wrapped in `VStack`, `HStack`, `ZStack`, or a custom container). It is **multi** when `body` produces multiple top-level views or branches between top-level shapes (`switch`, `if`/`else`). `Group` and `ForEach` are passthroughs, not containers, and do not make content unary.

`List` materializes all row ids up front. Unary rows have constant structural identity, so SwiftUI templates row ids from `ForEach` ids without running every row's `body`. Multi rows combine the explicit `ForEach` id with a structural identity marker for the branch that ran, so SwiftUI cannot template from row 1 and must evaluate every row body to compute ids.

```swift
// AVOID (multi): top-level switch varies structural identity per row
struct ItemRow: View {
    var item: Item
    var body: some View {
        switch item.kind {
        case .plain: Text(item.title)
        case .highlighted: Text(item.title).bold()
        }
    }
}
// PREFER (unary): wrap branching content in a single-root container
struct ItemRow: View {
    var item: Item
    var body: some View {
        VStack {
            switch item.kind {
            case .plain: Text(item.title)
            case .highlighted: Text(item.title).bold()
            }
        }
    }
}
```

Do not replace a branching `switch` with conditional modifiers; that breaks once branches return different view types (`Text` vs `Image` vs `Divider`). Wrap the branch in a container instead.

### Top-level `if` without `else` is multi

An `if` without `else` yields 0 or 1 views, which is not a constant view count and defeats the fast path. Wrap it in a single-root container when the row has optional interior content; filter the collection before `ForEach` when matching elements should not be rows at all.

### Avoid `AnyView` as a `ForEach` row

`AnyView` erases structural identity and forces `List` to evaluate every row body. Do not replace `AnyView` with a `@ViewBuilder` helper returning `some View` with a bare `switch` (still multi-shape `_ConditionalContent`). Use a concrete row `View` struct whose `switch` or `if`/`else` sits inside a single-root container.

## Diagnosing with `-LogForEachSlowPath`

Launch the app with `-LogForEachSlowPath YES` to log every `ForEach` inside a lazy container (`List`, `LazyVStack`, and similar) whose row body produces a non-constant number of views.
