# Krakozhia Repository Rules

- Do not add `workflow.GetVersion`, workflow patching, or mixed-version server/worker backward-compatibility branches in `krakozhia` Temporal review workflows. Krakozhia runs on a single-user deployment where the server and workers upgrade together, and active audit workflows can be cancelled or restarted on upgrade.
