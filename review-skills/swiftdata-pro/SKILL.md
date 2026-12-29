---
name: swiftdata-pro
description: Writes, reviews, and improves SwiftData code using modern APIs and best practices. Use when reading, writing, or reviewing projects that use SwiftData.
license: MIT
metadata:
  author: Paul Hudson
  version: "1.0"
---

# SwiftData Pro

- Target Swift 6.2 or later with modern Swift concurrency.
- Use SwiftData instead of Core Data unless a feature requires Core Data.
- Do not introduce third-party frameworks without asking.

## References

Load only the references matching the task:

- `references/core-rules.md` - Autosaving, relationships, delete rules, property restrictions, `FetchDescriptor` optimization.
- `references/predicates.md` - Supported predicate operations, runtime-crashing patterns, unsupported methods.
- `references/cloudkit.md` - CloudKit constraints (uniqueness, optionality, eventual consistency).
- `references/indexing.md` - Single and compound property indexes (iOS 18+).
- `references/class-inheritance.md` - Model subclassing (iOS 26+), `@available` requirements, schema setup, predicate filtering.
