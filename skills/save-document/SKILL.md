---
name: save-document
description: Save a completed design spec, plan, review report, guide, or benchmark measurement to the central knowledge base. Use instead of committing working design docs into project repositories.
---

Write long-form documents as Markdown in the session scratch folder first, then upload them to the knowledge base.

When the `krakozhia` MCP server is connected, prefer `save_document`, `save_learning`, `save_resource`, and `record_benchmark`. Call `save_learning` immediately during the turn when the user corrects you or states a reusable preference.

From `Bash`:

- Save or update a document revision: `krakozhia save --name <name> --type <spec|plan|report|guide|decision> [--project P] <file>`
- Update an existing document: run `krakozhia show <project>/<name>` to read the current revision, write edits to a scratch file, and run `krakozhia save` again with the same `--name`.
- Push global instructions: `krakozhia instructions push [--file PATH]`
- Save, approve, reject, or assign a collaboration learning: `krakozhia learnings save --id <slug> [--project <P|general>] [--languages <L1,L2>] --category <cat> --title "<title>" --content "<text>"`, `krakozhia learnings <approve|reject> <slug>`, `krakozhia learnings project <slug> <project|general>`, or `krakozhia learnings languages <slug> <L1,L2|none>`
- Save or delete a curated reading resource: `krakozhia resources save --id <slug> --title "<title>" --url "<https://...>" --when "<trigger>" [--project <P|general>] [--languages <L1,L2>] [--topics <T1,T2>] [--notes "<text>"]` or `krakozhia resources delete <slug>`
- Record a numeric benchmark or improvement measurement: `krakozhia bench record --project P --suite S --metric M --value <num> --unit <unit> [--baseline <id>] [--status baseline|kept|reverted|info] [--commit <sha>] [--branch <name>] [--notes "<summary>"]`
