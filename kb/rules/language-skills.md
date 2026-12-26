---
trigger: always_on
description: Require loading Rust, Go, and Swift rules and task-relevant skills before editing, testing, or reviewing code, and pass exact skill paths to subagents.
---

# Language Skill Loading

- Before writing, editing, testing, or reviewing Rust, C, or C++ files (`.rs`, `Cargo.toml`, `.c`, `.h`, `.cc`, `.cpp`, `.cxx`, `.hh`, `.hpp`, `.hxx`), read `~/.agents/skills/rust-c-rules/SKILL.md` first, then read every task-relevant `SKILL.md` and `references/*.md` listed there.
- Before writing, editing, testing, or reviewing Go files (`.go`, `go.mod`, `go.work`), read `~/.agents/skills/go-rules/SKILL.md` and `~/.agents/skills/use-modern-go/SKILL.md`, run `sh ~/.agents/skills/use-modern-go/scripts/run-tool.sh list --file-path <file>`, and read any task-relevant domain skill listed in `go-rules`.
- Before writing, editing, testing, or reviewing Swift or Xcode files (`.swift`, `.xcconfig`, `.pbxproj`), read `~/.agents/skills/swift-rules/SKILL.md` first, then read every task-relevant `SKILL.md` and `references/*.md` listed there.
- Do not skip skill reads for small fixes, review revisions, or after context compaction.
- Every `invoke_subagent`, `run_workflow`, or `swarm` worker brief for a Rust, C/C++, Go, or Swift implementer, test runner, or reviewer must include the exact `SKILL.md` and `references/*.md` paths from the matching `*-rules` skill and instruct the agent to read them first.
