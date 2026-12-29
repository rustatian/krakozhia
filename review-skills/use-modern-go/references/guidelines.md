# Modern Go Guidelines Reference (go-modern-guidelines v0.1.1)

All 54 rules extracted from `github.com/JetBrains/go-modern-guidelines@v0.1.1`, grouped newest Go version first.

## Go 1.27

### `generic_methods`

```text
Since: Go 1.27

  Summary:
    Use generic methods instead of package-level generic helper functions when the operation naturally belongs to the type itself.

  Details:
    Generic methods keep operations in the namespace of the type that owns them. Keep package-level helpers for operations that do not naturally belong to one receiver type.

  Examples:

  Before:
    type Set[T comparable] map[T]struct{}
    
    func Map[T comparable, U any](s Set[T], f func(T) U) []U {
      out := make([]U, 0, len(s))
      for value := range s {
        out = append(out, f(value))
      }
      return out
    }
    
    names := Map(users, func(user User) string {
      return user.Name
    })

  After:
    type Set[T comparable] map[T]struct{}
    
    func (s Set[T]) Map[U any](f func(T) U) []U {
      out := make([]U, 0, len(s))
      for value := range s {
        out = append(out, f(value))
      }
      return out
    }
    
    names := users.Map(func(user User) string {
      return user.Name
    })
```

### `json_v2`

```text
Since: Go 1.27

  Summary:
    Use encoding/json/v2 for new JSON code in Go 1.27+; leave existing encoding/json code unchanged unless migration is explicitly requested.

  Details:
    encoding/json/v2 has stricter, more interoperable defaults: it rejects invalid UTF-8 and duplicate object names, encodes nil slices and maps as empty arrays and objects, and reports invalid JSON-related Go types. Prefer these defaults in new code. Do not replace encoding/json in existing code unless migration is explicitly requested, because even a compiling import change can alter wire behavior. For an explicit migration, begin with jsonv1.DefaultOptionsV1(), test serialized output and accepted input, then remove or override compatibility options deliberately; later options take precedence.

  Examples:

  Example 1:

  Before:
    import "encoding/json"
    
    type Pet struct {
      Name      string
      Nicknames []string
    }
    
    body, err := json.Marshal(Pet{Name: "Remi"})
    // body is {"Name":"Remi","Nicknames":null}

  After:
    import "encoding/json/v2"
    
    type Pet struct {
      Name      string
      Nicknames []string
    }
    
    // New code uses v2's stricter defaults.
    body, err := json.Marshal(Pet{Name: "Remi"})
    // body is {"Name":"Remi","Nicknames":[]}

  Example 2:

  Before:
    import "encoding/json"
    
    type Pet struct {
      Name      string
      Nicknames []string
    }
    
    // Leave existing v1 code unchanged unless migration is requested.
    body, err := json.Marshal(Pet{Name: "Remi"})
    // Existing consumers receive {"Name":"Remi","Nicknames":null}.

  After:
    import (
      jsonv1 "encoding/json"
      json "encoding/json/v2"
    )
    
    type Pet struct {
      Name      string
      Nicknames []string
    }
    
    // For an explicit migration, retain existing wire behavior first.
    body, err := json.Marshal(
      Pet{Name: "Remi"},
      jsonv1.DefaultOptionsV1(),
    )
    // Existing consumers still receive {"Name":"Remi","Nicknames":null}.

  Example 3:

  Before:
    import (
      jsonv1 "encoding/json"
      json "encoding/json/v2"
    )
    
    type Pet struct {
      Name      string
      Nicknames []string
    }
    
    body, err := json.Marshal(
      Pet{Name: "Remi"},
      jsonv1.DefaultOptionsV1(),
    )
    // body is {"Name":"Remi","Nicknames":null}

  After:
    import (
      jsonv1 "encoding/json"
      json "encoding/json/v2"
    )
    
    type Pet struct {
      Name      string
      Nicknames []string
    }
    
    // Then adopt v2 behavior only after verifying consumers.
    body, err := json.Marshal(
      Pet{Name: "Remi"},
      jsonv1.DefaultOptionsV1(),
      json.FormatNilSliceAsNull(false),
    )
    // body is {"Name":"Remi","Nicknames":[]}
```

### `promoted_field_literals`

```text
Since: Go 1.27

  Summary:
    Set embedded struct fields directly with promoted field names in Go 1.27+ struct literals instead of constructing the embedded struct explicitly.

  Details:
    Go 1.27 allows keyed struct literals to set fields promoted from embedded struct types directly. Use Field: value in the outer literal instead of Embedded: Embedded{Field: value} when you are just setting promoted fields. Do not mix a promoted field with the embedded field that promotes it; pointer-embedded paths are not supported.

  Examples:

  Before:
    type AuditInfo struct {
      CreatedBy string
      UpdatedBy string
    }
    
    type Document struct {
      AuditInfo
      Name string
      Path string
    }
    
    doc := Document{
      AuditInfo: AuditInfo{
        CreatedBy: "alice",
        UpdatedBy: "alice",
      },
      Name: "report.pdf",
      Path: "/documents/report.pdf",
    }

  After:
    type AuditInfo struct {
      CreatedBy string
      UpdatedBy string
    }
    
    type Document struct {
      AuditInfo
      Name string
      Path string
    }
    
    doc := Document{
      CreatedBy: "alice",
      UpdatedBy: "alice",
      Name:      "report.pdf",
      Path:      "/documents/report.pdf",
    }
```

### `strings_bytes_cut_last`

```text
Since: Go 1.27

  Summary:
    Use strings.CutLast and bytes.CutLast instead of LastIndex plus manual slicing around the last separator.

  Details:
    CutLast splits around the final separator and returns before, after, and found. It removes LastIndex checks and manual separator-length slicing.

  Examples:

  Example 1:

  Before:
    i := strings.LastIndex(path, "/")
    if i < 0 {
      return "", path, false
    }
    dir, file := path[:i], path[i+1:]

  After:
    dir, file, found := strings.CutLast(path, "/")

  Example 2:

  Before:
    i := bytes.LastIndex(line, []byte(":"))
    if i < 0 {
      return nil, line, false
    }
    name, value := line[:i], line[i+1:]

  After:
    name, value, found := bytes.CutLast(line, []byte(":"))
```

### `stdlib_uuid`

```text
Since: Go 1.27

  Summary:
    Use the standard library uuid package instead of third-party libraries or custom UUID implementations when targeting Go 1.27+.

  Details:
    The standard uuid package covers common UUID generation and parsing without an external dependency. Keep a third-party package only when targeting older Go versions or needing behavior outside the standard API.

  Examples:

  Example 1:

  Before:
    import googleuuid "github.com/google/uuid"
    
    id := googleuuid.New()
    text := id.String()

  After:
    import "uuid"
    
    id := uuid.New()
    text := id.String()

  Example 2:

  Before:
    id, err := googleuuid.Parse(raw)
    if err != nil {
      return err
    }

  After:
    id, err := uuid.Parse(raw)
    if err != nil {
      return err
    }
```

### `url_clone`

```text
Since: Go 1.27

  Summary:
    Use net/url URL.Clone and Values.Clone methods to copy URLs and URL values instead of manual copying.

  Details:
    URL.Clone and Values.Clone create deep copies using net/url's own representation. They avoid partial manual copies that can accidentally share mutable slices or miss URL fields.

  Examples:

  Example 1:

  Before:
    copy := new(url.URL)
    *copy = *base
    if base.User != nil {
      username := base.User.Username()
      if password, ok := base.User.Password(); ok {
        copy.User = url.UserPassword(username, password)
      } else {
        copy.User = url.User(username)
      }
    }

  After:
    copy := base.Clone()

  Example 2:

  Before:
    copy := make(url.Values, len(values))
    for key, items := range values {
      copy[key] = append([]string(nil), items...)
    }

  After:
    copy := values.Clone()
```

## Go 1.26

### `new_expression`

```text
Since: Go 1.26

  Summary:
    Use new(value) for pointer fields or arguments instead of generic/type-specific pointer helper functions or temporary variables used only for &value.

  Details:
    new(value) creates a *T from a value expression. In struct literals, prefer Field: new(value) for pointer fields over helper calls whose only purpose is returning &value; keep helpers only when they add behavior.

  Examples:

  Example 1:

  Before:
    func Pointer[T any](value T) *T {
      return &value
    }
    
    cfg := Config{
      Timeout: Pointer(30),
      Debug:   Pointer(true),
    }

  After:
    cfg := Config{
      Timeout: new(30),
      Debug:   new(true),
    }

  Example 2:

  Before:
    timeout := 30
    debug := true
    cfg := Config{
      Timeout: &timeout,
      Debug:   &debug,
    }

  After:
    cfg := Config{
      Timeout: new(30),
      Debug:   new(true),
    }
```

### `errors_as_type`

```text
Since: Go 1.26

  Summary:
    Use errors.AsType[T](err) when checking whether an error matches a specific type.

  Details:
    errors.AsType returns the matched error value and a boolean directly. It avoids a separate temporary variable and the pointer-to-target pattern required by errors.As.

  Examples:

  Before:
    var pathErr *os.PathError
    if errors.As(err, &pathErr) {
      handle(pathErr)
    }

  After:
    if pathErr, ok := errors.AsType[*os.PathError](err); ok {
      handle(pathErr)
    }
```

## Go 1.25

### `sync_waitgroup_go`

```text
Since: Go 1.25

  Summary:
    Use wg.Go when spawning goroutines tracked by a sync.WaitGroup.

  Details:
    WaitGroup.Go starts a goroutine and handles the matching Add and Done calls. Use it when the goroutine's lifetime is exactly what the WaitGroup should track.

  Examples:

  Before:
    var wg sync.WaitGroup
    for _, item := range items {
      wg.Add(1)
      go func() {
        defer wg.Done()
        process(item)
      }()
    }
    wg.Wait()

  After:
    var wg sync.WaitGroup
    for _, item := range items {
      wg.Go(func() {
        process(item)
      })
    }
    wg.Wait()
```

## Go 1.24

### `testing_t_context`

```text
Since: Go 1.24

  Summary:
    Use t.Context() when a test function needs a context tied to the test lifetime.

  Details:
    t.Context returns a context tied to the test lifetime. It removes manual background context setup when helper work should stop as the test is ending.

  Examples:

  Before:
    func TestFoo(t *testing.T) {
      ctx, cancel := context.WithCancel(context.Background())
      defer cancel()
      result := doSomething(ctx)
    }

  After:
    func TestFoo(t *testing.T) {
      ctx := t.Context()
      result := doSomething(ctx)
    }
```

### `json_omitzero`

```text
Since: Go 1.24

  Summary:
    Use omitzero on JSON-tagged bool, numeric, struct, and time fields whose zero value should be omitted; keep omitempty for empty strings, slices, and maps.

  Details:
    When adding or editing JSON struct tags, use omitzero when the Go zero value means the field is absent, such as false, 0, or a zero time. Use omitempty when JSON empty-value semantics are intended, especially empty strings, slices, and maps.

  Examples:

  Before:
    type CacheEntry struct {
      Name      string    `json:"name,omitempty"`
      Warm      bool      `json:"warm,omitempty"`
      Hits      int64     `json:"hits,omitempty"`
      ExpiresAt time.Time `json:"expiresAt,omitempty"`
    }

  After:
    type CacheEntry struct {
      Name      string    `json:"name,omitempty"`
      Warm      bool      `json:"warm,omitzero"`
      Hits      int64     `json:"hits,omitzero"`
      ExpiresAt time.Time `json:"expiresAt,omitzero"`
    }
```

### `testing_b_loop`

```text
Since: Go 1.24

  Summary:
    Use b.Loop() for the main loop in benchmark functions.

  Details:
    b.Loop is the modern benchmark loop. It manages benchmark iteration mechanics for you and can remove the need for manual timer control in the benchmark body.

  Examples:

  Before:
    func BenchmarkFoo(b *testing.B) {
      for i := 0; i < b.N; i++ {
        doWork()
      }
    }

  After:
    func BenchmarkFoo(b *testing.B) {
      for b.Loop() {
        doWork()
      }
    }
```

### `strings_split_seq`

```text
Since: Go 1.24

  Summary:
    Use strings or bytes SplitSeq and FieldsSeq helpers when iterating over split results.

  Details:
    SplitSeq and FieldsSeq stream substrings instead of allocating a slice of all parts. The same idea applies to the matching bytes package helpers.

  Examples:

  Example 1:

  Before:
    for _, part := range strings.Split(s, ",") {
      process(part)
    }

  After:
    for part := range strings.SplitSeq(s, ",") {
      process(part)
    }

  Example 2:

  Before:
    for _, field := range bytes.Fields(b) {
      process(field)
    }

  After:
    for field := range bytes.FieldsSeq(b) {
      process(field)
    }
```

## Go 1.23

### `maps_keys_values_iter`

```text
Since: Go 1.23

  Summary:
    Use maps.Keys or maps.Values directly as iterators instead of manually looping over a map.

  Details:
    maps.Keys and maps.Values can be ranged over directly when a slice is not needed. This avoids allocating a temporary collection just to iterate.

  Examples:

  Before:
    for k := range m {
      process(k)
    }

  After:
    for k := range maps.Keys(m) {
      process(k)
    }
```

### `slices_collect`

```text
Since: Go 1.23

  Summary:
    Use slices.Collect to build a slice from an iterator.

  Details:
    slices.Collect materializes an iterator into a slice when a slice is actually required. Prefer ranging over the iterator directly when streaming is enough.

  Examples:

  Before:
    keys := make([]string, 0, len(m))
    for k := range m {
      keys = append(keys, k)
    }

  After:
    keys := slices.Collect(maps.Keys(m))
```

### `slices_sorted`

```text
Since: Go 1.23

  Summary:
    Use slices.Sorted to collect and sort iterator values in one step.

  Details:
    slices.Sorted collects iterator values and sorts them in one call. It is useful for deterministic output from unordered sources such as map keys.

  Examples:

  Before:
    keys := make([]string, 0, len(m))
    for k := range m {
      keys = append(keys, k)
    }
    slices.Sort(keys)

  After:
    keys := slices.Sorted(maps.Keys(m))
```

### `time_tick_gc`

```text
Since: Go 1.23

  Summary:
    Use time.Tick when it fits; Go 1.23 can recover unreferenced tickers without requiring Stop for GC.

  Details:
    Go 1.23 made unreferenced tickers recoverable by the garbage collector. Use time.Tick for simple forever loops, and use time.NewTicker when you need Stop or Reset.

  Examples:

  Before:
    ticker := time.NewTicker(time.Second)
    defer ticker.Stop()
    for range ticker.C {
      poll()
    }

  After:
    for range time.Tick(time.Second) {
      poll()
    }
```

## Go 1.22

### `range_over_int`

```text
Since: Go 1.22

  Summary:
    Use for i := range n when iterating from 0 to n-1.

  Details:
    Ranging over an integer is the concise Go 1.22 form for zero-based count loops. Keep a traditional for loop when you need a non-zero start, custom step, or changing bound.

  Examples:

  Before:
    for i := 0; i < len(items); i++ {
      process(items[i])
    }

  After:
    for i := range len(items) {
      process(items[i])
    }
```

### `loopvar_capture`

```text
Since: Go 1.22

  Summary:
    Do not add redundant loop-variable copies before closures or taking addresses; Go 1.22 gives each iteration its own variables.

  Details:
    Go 1.22 gives each loop iteration its own variables, so defensive copies like v := v are usually redundant before closures, goroutines, deferred functions, or appending &v. Keep an explicit copy only when it serves another purpose. If you need a pointer to the original slice element rather than the per-iteration copy, use &slice[i].

  Examples:

  Example 1:

  Before:
    for _, item := range items {
      item := item
      go func() {
        process(item)
      }()
    }

  After:
    for _, item := range items {
      go func() {
        process(item)
      }()
    }

  Example 2:

  Before:
    var selected []*Item
    for _, item := range items {
      item := item
      if item.Enabled {
        selected = append(selected, &item)
      }
    }

  After:
    var selected []*Item
    for _, item := range items {
      if item.Enabled {
        selected = append(selected, &item)
      }
    }
```

### `cmp_or`

```text
Since: Go 1.22

  Summary:
    Use cmp.Or to pick the first non-zero value from a fallback chain.

  Details:
    cmp.Or returns the first non-zero value from its arguments. It is concise for simple fallback chains, but remember that all arguments are evaluated before the call.

  Examples:

  Before:
    name := os.Getenv("NAME")
    if name == "" {
      name = "default"
    }

  After:
    name := cmp.Or(os.Getenv("NAME"), "default")
```

### `reflect_type_for`

```text
Since: Go 1.22

  Summary:
    Use reflect.TypeFor[T]() instead of reflect.TypeOf((*T)(nil)).Elem().

  Details:
    reflect.TypeFor returns the reflect.Type for a compile-time type parameter or type argument. It avoids nil-pointer tricks and is clearer for interface types.

  Examples:

  Before:
    typ := reflect.TypeOf((*T)(nil)).Elem()

  After:
    typ := reflect.TypeFor[T]()
```

### `http_servemux_patterns`

```text
Since: Go 1.22

  Summary:
    Use method-aware ServeMux patterns and r.PathValue for path parameters.

  Details:
    The modern ServeMux pattern syntax can include an HTTP method and named path wildcards. r.PathValue retrieves wildcard values without manual path trimming.

  Examples:

  Before:
    mux.HandleFunc("/api/", func(w http.ResponseWriter, r *http.Request) {
      if r.Method != http.MethodGet {
        http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
        return
      }
      id := strings.TrimPrefix(r.URL.Path, "/api/")
      handleID(w, r, id)
    })

  After:
    mux.HandleFunc("GET /api/{id}", func(w http.ResponseWriter, r *http.Request) {
      handleID(w, r, r.PathValue("id"))
    })
```

## Go 1.21

### `min_max`

```text
Since: Go 1.21

  Summary:
    Use built-in min and max instead of handwritten comparisons.

  Details:
    The min and max built-ins express ordered comparisons directly. They remove branch boilerplate when the logic is simply choosing the smaller or larger value.

  Examples:

  Before:
    if b > a {
      a = b
    }

  After:
    a = max(a, b)
```

### `clear`

```text
Since: Go 1.21

  Summary:
    Use clear(m) to delete all map entries or clear(s) to zero slice elements.

  Details:
    clear is the idiomatic built-in for removing all map entries or zeroing the elements of a slice. For slices it preserves the slice length and capacity.

  Examples:

  Before:
    for k := range m {
      delete(m, k)
    }

  After:
    clear(m)
```

### `slices_contains`

```text
Since: Go 1.21

  Summary:
    Use slices.Contains instead of a manual search loop.

  Details:
    slices.Contains is the direct membership test for slices of comparable values. It replaces a manual search loop whose only result is whether the element is present.

  Examples:

  Before:
    found := false
    for _, item := range items {
      if item == x {
        found = true
        break
      }
    }

  After:
    found := slices.Contains(items, x)
```

### `slices_index`

```text
Since: Go 1.21

  Summary:
    Use slices.Index to find the index of an element, returning -1 when absent.

  Details:
    slices.Index is the direct index lookup for slices of comparable values. It returns -1 when the value is absent, matching the common handwritten convention.

  Examples:

  Before:
    index := -1
    for i, item := range items {
      if item == x {
        index = i
        break
      }
    }

  After:
    index := slices.Index(items, x)
```

### `slices_index_func`

```text
Since: Go 1.21

  Summary:
    Use slices.IndexFunc to find an element by predicate.

  Details:
    slices.IndexFunc is the standard predicate-based lookup. Use it when the match depends on fields, derived values, or any condition other than direct equality.

  Examples:

  Before:
    index := -1
    for i, item := range items {
      if item.ID == id {
        index = i
        break
      }
    }

  After:
    index := slices.IndexFunc(items, func(item Item) bool {
      return item.ID == id
    })
```

### `slices_sort_func`

```text
Since: Go 1.21

  Summary:
    Use slices.SortFunc with cmp.Compare instead of sort.Slice for typed comparisons.

  Details:
    slices.SortFunc compares typed elements directly, avoiding sort.Slice closures that index back into the slice. cmp.Compare is the usual comparator for ordered fields.

  Examples:

  Before:
    sort.Slice(items, func(i, j int) bool {
      return items[i].X < items[j].X
    })

  After:
    slices.SortFunc(items, func(a, b Item) int {
      return cmp.Compare(a.X, b.X)
    })
```

### `slices_sort`

```text
Since: Go 1.21

  Summary:
    Use slices.Sort for slices of ordered values.

  Details:
    slices.Sort is the generic sort for slices of ordered values. It replaces older type-specific helpers and simple sort.Slice calls.

  Examples:

  Before:
    sort.Ints(values)

  After:
    slices.Sort(values)
```

### `slices_max_min`

```text
Since: Go 1.21

  Summary:
    Use slices.Max and slices.Min instead of manual loops over ordered values.

  Details:
    slices.Max and slices.Min capture the common non-empty-slice scan for an ordered maximum or minimum. Keep explicit logic when empty slices or custom comparison rules need special handling.

  Examples:

  Before:
    maxValue := values[0]
    for _, value := range values[1:] {
      if value > maxValue {
        maxValue = value
      }
    }

  After:
    maxValue := slices.Max(values)
```

### `slices_reverse`

```text
Since: Go 1.21

  Summary:
    Use slices.Reverse instead of a manual swap loop.

  Details:
    slices.Reverse performs an in-place reversal without hand-written index math. It is clearer and less error-prone than open-coded swap loops.

  Examples:

  Before:
    for i, j := 0, len(items)-1; i < j; i, j = i+1, j-1 {
      items[i], items[j] = items[j], items[i]
    }

  After:
    slices.Reverse(items)
```

### `slices_compact`

```text
Since: Go 1.21

  Summary:
    Use slices.Compact to remove consecutive duplicates in place.

  Details:
    slices.Compact removes consecutive duplicate values in place. If the goal is to remove all duplicates, sort or otherwise group equal values first.

  Examples:

  Before:
    out := values[:0]
    for i, value := range values {
      if i == 0 || value != values[i-1] {
        out = append(out, value)
      }
    }
    values = out

  After:
    values = slices.Compact(values)
```

### `slices_clip`

```text
Since: Go 1.21

  Summary:
    Use slices.Clip to remove unused capacity.

  Details:
    slices.Clip limits a slice's capacity to its length. Use it to stop retaining excess backing-array capacity or to prevent later appends from reusing hidden capacity.

  Examples:

  Before:
    s = s[:len(s):len(s)]

  After:
    s = slices.Clip(s)
```

### `slices_clone`

```text
Since: Go 1.21

  Summary:
    Use slices.Clone to copy a slice.

  Details:
    slices.Clone returns a shallow copy of a slice using the standard helper. It is clearer than append-copy boilerplate and preserves nil slices.

  Examples:

  Before:
    copied := append([]T(nil), values...)

  After:
    copied := slices.Clone(values)
```

### `maps_clone`

```text
Since: Go 1.21

  Summary:
    Use maps.Clone instead of manual map iteration.

  Details:
    maps.Clone returns a shallow copy of a map using the standard helper. It preserves nil maps and makes the copy operation explicit.

  Examples:

  Before:
    copied := make(map[string]int, len(src))
    for k, v := range src {
      copied[k] = v
    }

  After:
    copied := maps.Clone(src)
```

### `maps_copy`

```text
Since: Go 1.21

  Summary:
    Use maps.Copy to copy entries from one map into another.

  Details:
    maps.Copy copies all entries from one map into another, overwriting existing keys in the destination. It replaces loops whose body only assigns dst[k] = v.

  Examples:

  Before:
    for k, v := range src {
      dst[k] = v
    }

  After:
    maps.Copy(dst, src)
```

### `maps_delete_func`

```text
Since: Go 1.21

  Summary:
    Use maps.DeleteFunc to delete map entries that match a predicate.

  Details:
    maps.DeleteFunc deletes entries selected by a predicate. It keeps the filtering condition in one callback and avoids hand-written delete loops.

  Examples:

  Before:
    for k, v := range m {
      if shouldDelete(k, v) {
        delete(m, k)
      }
    }

  After:
    maps.DeleteFunc(m, func(k string, v int) bool {
      return shouldDelete(k, v)
    })
```

### `sync_once_func`

```text
Since: Go 1.21

  Summary:
    Use sync.OnceFunc instead of sync.Once plus a wrapper closure.

  Details:
    sync.OnceFunc wraps a function so that the returned function runs it at most once. It is a compact fit for idempotent cleanup or one-time initialization hooks.

  Examples:

  Before:
    var once sync.Once
    cleanup := func() {
      once.Do(func() {
        close(ch)
      })
    }

  After:
    cleanup := sync.OnceFunc(func() {
      close(ch)
    })
```

### `sync_once_value`

```text
Since: Go 1.21

  Summary:
    Use sync.OnceValue to memoize a computed value.

  Details:
    sync.OnceValue memoizes a computed value safely across goroutines. It replaces a sync.Once plus a separate result variable and getter closure.

  Examples:

  Before:
    var once sync.Once
    var value T
    getter := func() T {
      once.Do(func() {
        value = computeValue()
      })
      return value
    }

  After:
    getter := sync.OnceValue(func() T {
      return computeValue()
    })
```

### `context_after_func`

```text
Since: Go 1.21

  Summary:
    Use context.AfterFunc to run cleanup when a context is canceled.

  Details:
    context.AfterFunc registers work to run after cancellation and returns a stop function. It avoids starting a goroutine whose only job is to wait on ctx.Done.

  Examples:

  Before:
    go func() {
      <-ctx.Done()
      cleanup()
    }()

  After:
    stop := context.AfterFunc(ctx, cleanup)
    defer stop()
```

### `context_timeout_deadline_cause`

```text
Since: Go 1.21

  Summary:
    Use timeout and deadline contexts with causes when callers need to inspect the cancellation reason.

  Details:
    Timeout and deadline causes let callers distinguish the reason for cancellation with context.Cause. Use them when ctx.Err is too coarse for diagnostics or control flow.

  Examples:

  Before:
    ctx, cancel := context.WithTimeout(parent, d)
    defer cancel()

  After:
    ctx, cancel := context.WithTimeoutCause(parent, d, errTimeout)
    defer cancel()
```

## Go 1.20

### `strings_clone`

```text
Since: Go 1.20

  Summary:
    Use strings.Clone to copy a string without retaining shared backing memory.

  Details:
    strings.Clone forces a string copy. Use it when retaining a small string derived from a much larger string would otherwise keep the larger backing memory alive.

  Examples:

  Before:
    copied := string([]byte(s))

  After:
    copied := strings.Clone(s)
```

### `bytes_clone`

```text
Since: Go 1.20

  Summary:
    Use bytes.Clone to copy a byte slice.

  Details:
    bytes.Clone communicates that a new byte slice is required. It avoids append-copy boilerplate and preserves the standard library's nil-slice behavior.

  Examples:

  Before:
    copied := append([]byte(nil), b...)

  After:
    copied := bytes.Clone(b)
```

### `strings_cut_prefix_suffix`

```text
Since: Go 1.20

  Summary:
    Use strings.CutPrefix or strings.CutSuffix when you need both the trimmed result and whether it matched.

  Details:
    CutPrefix and CutSuffix combine the match check and trimming operation. They avoid writing HasPrefix or HasSuffix followed by a second operation that repeats the same condition.

  Examples:

  Before:
    if strings.HasPrefix(s, "pre:") {
      rest := strings.TrimPrefix(s, "pre:")
      use(rest)
    }

  After:
    if rest, ok := strings.CutPrefix(s, "pre:"); ok {
      use(rest)
    }
```

### `errors_join`

```text
Since: Go 1.20

  Summary:
    Use errors.Join to combine multiple errors while preserving error matching.

  Details:
    errors.Join combines multiple non-nil errors while preserving error matching through errors.Is and errors.As. It returns nil when there are no non-nil errors.

  Examples:

  Before:
    if err1 != nil && err2 != nil {
      return fmt.Errorf("%v; %w", err1, err2)
    }

  After:
    return errors.Join(err1, err2)
```

### `context_cancel_cause`

```text
Since: Go 1.20

  Summary:
    Use context.WithCancelCause and context.Cause when cancellation needs to carry an error cause.

  Details:
    Cancellation causes let code record why a context was canceled. Callers can inspect context.Cause(ctx) instead of only seeing the broad ctx.Err result.

  Examples:

  Before:
    ctx, cancel := context.WithCancel(parent)
    cancel()

  After:
    ctx, cancel := context.WithCancelCause(parent)
    cancel(err)
    cause := context.Cause(ctx)
```

## Go 1.19

### `fmt_appendf`

```text
Since: Go 1.19

  Summary:
    Use fmt.Appendf when appending formatted text to a byte slice and an intermediate fmt.Sprintf string is unnecessary.

  Details:
    fmt.Appendf writes formatted output directly into a byte slice. It is useful when code is already accumulating []byte and the extra string allocation from fmt.Sprintf is not needed.

  Examples:

  Before:
    buf = append(buf, []byte(fmt.Sprintf("x=%d", x))...)

  After:
    buf = fmt.Appendf(buf, "x=%d", x)
```

### `atomic_types`

```text
Since: Go 1.19

  Summary:
    Use typed atomics such as atomic.Bool, atomic.Int64, and atomic.Pointer[T] instead of untyped atomic functions.

  Details:
    Typed atomic wrapper values keep the storage and the atomic operations together. They make the value type visible, reduce accidental non-atomic access, and avoid old pointer-alignment pitfalls.

  Examples:

  Example 1:

  Before:
    var enabled int32
    atomic.StoreInt32(&enabled, 1)
    if atomic.LoadInt32(&enabled) != 0 {
      run()
    }

  After:
    var enabled atomic.Bool
    enabled.Store(true)
    if enabled.Load() {
      run()
    }

  Example 2:

  Before:
    var ptr unsafe.Pointer
    atomic.StorePointer(&ptr, unsafe.Pointer(cfg))

  After:
    var ptr atomic.Pointer[Config]
    ptr.Store(cfg)
```

## Go 1.18

### `any`

```text
Since: Go 1.18

  Summary:
    Use any instead of interface{}.

  Details:
    any is the built-in alias for interface{} introduced with generics. Use it for unconstrained values and type parameters so the code reads in current Go terminology.

  Examples:

  Before:
    func Decode(v interface{}) error {
      return nil
    }

  After:
    func Decode(v any) error {
      return nil
    }
```

### `bytes_cut`

```text
Since: Go 1.18

  Summary:
    Use bytes.Cut instead of bytes.Index plus manual slicing.

  Details:
    bytes.Cut returns before, after, and found in one call. It avoids duplicated Index checks and separator-length arithmetic while returning slices of the original byte slice.

  Examples:

  Before:
    i := bytes.Index(b, sep)
    if i < 0 {
      return nil, nil, false
    }
    before, after := b[:i], b[i+len(sep):]

  After:
    before, after, found := bytes.Cut(b, sep)
```

### `strings_cut`

```text
Since: Go 1.18

  Summary:
    Use strings.Cut instead of strings.Index plus manual slicing.

  Details:
    strings.Cut returns before, after, and found in one call. It makes split-at-first-separator logic explicit and removes manual Index checks and slicing.

  Examples:

  Before:
    i := strings.Index(s, ":")
    if i < 0 {
      return "", "", false
    }
    key, value := s[:i], s[i+1:]

  After:
    key, value, found := strings.Cut(s, ":")
```

## Go 1.13

### `errors_is`

```text
Since: Go 1.13

  Summary:
    Use errors.Is(err, target) instead of err == target so wrapped errors are handled correctly.

  Details:
    errors.Is walks wrapped errors and honors custom Is methods. Direct equality only matches the exact sentinel value and misses errors wrapped with fmt.Errorf or custom wrappers.

  Examples:

  Before:
    if err == os.ErrNotExist {
      return nil
    }

  After:
    if errors.Is(err, os.ErrNotExist) {
      return nil
    }
```

## Go 1.8

### `time_until`

```text
Since: Go 1.8

  Summary:
    Use time.Until(deadline) instead of deadline.Sub(time.Now()).

  Details:
    time.Until is the standard spelling for remaining time before a deadline. It is equivalent to deadline.Sub(time.Now()) but reads in the direction the caller cares about.

  Examples:

  Before:
    remaining := deadline.Sub(time.Now())

  After:
    remaining := time.Until(deadline)
```

## Go 1.0

### `time_since`

```text
Since: Go 1.0

  Summary:
    Use time.Since(start) instead of time.Now().Sub(start).

  Details:
    time.Since is the standard spelling for elapsed time from a recorded start. It keeps the time.Now call inside the time package helper and makes the intent easier to scan.

  Examples:

  Before:
    elapsed := time.Now().Sub(start)

  After:
    elapsed := time.Since(start)
```
