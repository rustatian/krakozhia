# View Structure

A view is SwiftUI's unit of invalidation. Factoring changes which views re-evaluate, and `init` runs frequently. For input-narrowing rules, see `dataflow.md`.

## Use Separate `View` Structs for Sections

Factor distinct sections (header, list, footer, sidebar + main, content + counter, and multi-section detail views such as `ProductDetailView`) into separate `View` structs, not `private var` computed properties or `@ViewBuilder` helpers. Computed properties inline into the parent `body` and share its invalidation boundary, so changing one section's state re-evaluates every section.

Pass each section only the fields it reads (see `dataflow.md`). Keep computed properties or small `@ViewBuilder` helpers only for tiny fragments reused two or three times in the same body with no independent invalidation boundary.

```swift
// AVOID: toggling isExpanded re-evaluates header, details, and footer
struct ProfileView: View {
    @State private var isExpanded = false
    let user: User
    let stats: Stats
    var body: some View { VStack { header; details; footer } }
    private var header: some View { Text(user.name).font(.title) }
    private var details: some View { if isExpanded { Text(user.bio) } }
    private var footer: some View { Label("\(stats.followers)", systemImage: "person.2") }
}

// PREFER: toggling isExpanded skips ProfileHeader and ProfileFooter
struct ProfileView: View {
    @State private var isExpanded = false
    let user: User
    let stats: Stats
    var body: some View {
        VStack {
            ProfileHeader(name: user.name)
            ProfileDetails(bio: user.bio, isExpanded: isExpanded)
            ProfileFooter(followers: stats.followers)
        }
    }
}
struct ProfileHeader: View {
    let name: String
    var body: some View { Text(name).font(.title) }
}
struct ProfileDetails: View {
    let bio: String; let isExpanded: Bool
    var body: some View { if isExpanded { Text(bio) } }
}
struct ProfileFooter: View {
    let followers: Int
    var body: some View { Label("\(followers)", systemImage: "person.2") }
}
```

## Keep View `init` Cheap

`init` is not a one-time setup hook; it runs on every parent `body` evaluation (many times per second in `List`, `LazyVStack`, scroll containers, or animations). Keep `init` as constant-time copies of inputs into stored properties. Do not decode JSON, touch the file system, allocate `DateFormatter`, or build large structures in `init`.

Move decoding and preparation into the model layer or `.task`, use `Text(date, format: ...)` for cached locale-aware formatting, and store one-time lifetime caches on an `@State`-owned `@Observable` model.

```swift
// AVOID: decodes JSON and allocates DateFormatter on every parent body pass
init(rawJSON: Data, date: Date) {
    self.summary = try! JSONDecoder().decode(WeatherSummary.self, from: rawJSON)
    let f = DateFormatter(); f.dateStyle = .medium
    self.formattedDate = f.string(from: date)
}

// PREFER: prepared inputs and SwiftUI format style
struct WeatherCard: View {
    let summary: WeatherSummary
    let date: Date
    var body: some View {
        VStack {
            Text(summary.headline)
            Text(date, format: .dateTime.day().month().year())
        }
    }
}
```

## Avoid Single-Child `Group`

`Group { SomeView() }` adds a `Group<SomeView>` wrapper with no visual effect, causing extra type-checking overhead on every chained modifier (especially long chains such as `.onChange`, `.background`, and `.frame`). Drop `Group` for one concrete view and apply modifiers directly. Keep `Group` for multiple siblings (`TupleView`), `ForEach`, or `if`/`else` (`_ConditionalContent`) so shared modifiers apply uniformly without changing layout.

```swift
// AVOID: single concrete child
Group { Text(status) }.padding(.horizontal, 8)
// PREFER: chain directly on the child
Text(status).padding(.horizontal, 8)

// PREFER: Group over siblings or if/else shares modifiers without changing layout
Group {
    if let label { Text(label) } else { Color.clear }
}
.accessibilityHidden(label == nil)
```
