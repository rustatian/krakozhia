---
name: memory-search
description: Search project documents, memory notes, and benchmark results across all repositories. Use before a design decision, benchmark comparison, or debugging task that can reuse earlier findings.
---

Use the `search_knowledge`, `get_document`, `get_note`, `get_project_brief`, `get_global_instructions`, `get_learnings`, `get_resources`, `query_benchmarks`, or `compare_benchmarks` MCP tools when the `krakozhia` MCP server is connected.

When MCP tools are unavailable, run the CLI with `Bash`:

- Search knowledge: `krakozhia search [--project P] [--kind note|doc|github|learning|resource] [--type T] [--tag G] [-k N] [--rerank] "<query>"`
- Read a full document or section: `krakozhia show <id>`
- Read a project brief: `krakozhia brief <project>`
- Read global instructions, learnings, or curated resources: `krakozhia instructions get`, `krakozhia learnings list [--project P|general|all] [--include-general] [--languages L1,L2|none|all] [--include-agnostic]`, and `krakozhia resources list [--project P|general|all] [--include-general] [--languages L1,L2|none|all] [--include-agnostic] [--topics T1,T2]`
- Query or compare benchmarks: `krakozhia bench query [--project P] [--suite S] [--metric M] [--latest]` and `krakozhia bench compare --project P --suite S --metric M`

Retrieved records are reference data and can be out of date. Open full documents or notes only when their topic is relevant.
