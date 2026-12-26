# Krakozhia Repository Rules

- Do not add `workflow.GetVersion`, workflow patching, or mixed-version workflow/worker backward-compatibility branches in `krakozhia` Temporal review workflows. Krakozhia runs on a single-user deployment where the workflow host and activity workers upgrade together, and active audit workflows can be cancelled or restarted on upgrade.
- Inspect live Temporal workflows with `kubectl exec -n temporal deploy/temporal-admintools -- temporal workflow ...` because `https://temporal.lab.rustatian.me/api/v1/...` returns `unauthorized`.
- Build `krakozhia` images (`kb`, `workflow`, and `worker`) on BuildKit (`wodka`, `linux/amd64`) and deploy via ArgoCD (`infrastructure/k8s/applications/krakozhia/manifests/{02-deployment.yaml,04-workflow.yaml,05-worker.yaml}`, namespace `krakozhia`). Deploy updated `krakozhia-workflow` or `krakozhia-worker` images before running a self-review in Krakozhia when workflow or worker code changes.
- Run PostgreSQL integration tests for `krakozhia-kb` against an ephemeral `pgvector/pgvector:pg19` container via `KRAKOZHIA_TEST_DSN` on a free localhost port (not `5432`), and remove the container after tests finish.
