---
trigger: always_on
description: Require loading Rust, Go, and Swift rules and task-relevant skills before editing, testing, or reviewing code, and pass exact skill paths to subagents.
---

# Language Skill Loading

- Before writing, editing, testing, or reviewing Rust or C/FFI files (`.rs`, `Cargo.toml`, `.c`, `.h`), read `~/.agents/skills/rust-c-rules/SKILL.md` first, then read every task-relevant `SKILL.md` and `references/*.md` listed there.
- Before writing, editing, testing, or reviewing Go files (`.go`, `go.mod`), read `~/.agents/skills/go-rules/SKILL.md` and `~/.agents/skills/use-modern-go/SKILL.md`, run `sh ~/.agents/skills/use-modern-go/scripts/run-tool.sh list --file-path <file>`, and read any task-relevant domain skill listed in `go-rules`.
- Before finishing any Go change or Go code review when `.golangci.yml` or `.golangci.yaml` exists or CI runs `golangci-lint`, run `golangci-lint run` (and `GOOS=windows GOARCH=amd64 golangci-lint run` when CI lints Windows), fix real findings cleanly, and suppress only verified false positives with a narrow documented `//nolint` directive.
- Before writing, editing, testing, or reviewing Swift or Xcode files (`.swift`, `.xcconfig`, `.pbxproj`), read `~/.agents/skills/swift-rules/SKILL.md` first, then read every task-relevant `SKILL.md` and `references/*.md` listed there.
- Do not skip skill reads for small fixes, review revisions, or after context compaction.
- Every `invoke_subagent` prompt for a Rust, Go, or Swift implementer or reviewer must include the exact `SKILL.md` and `references/*.md` paths from the matching `*-rules` skill and instruct the subagent to read them first.
