# Kubernetes Deployment Examples

These Kustomize manifests deploy `krakozhia` on Kubernetes using PostgreSQL with `pgvector` and Google Cloud Vertex AI inference.

## Prerequisites

- A PostgreSQL 19 database (PostgreSQL 17 and 18 are also supported) with `pgvector` and `pg_trgm` enabled.
- A Google Cloud project with `aiplatform.googleapis.com` and `discoveryengine.googleapis.com` enabled.
- A least-privilege GCP service account with `roles/aiplatform.user` and `roles/discoveryengine.viewer` (or Workload Identity Federation).

## Deploy `krakozhia`

Create the namespace, the `krakozhia-config` Secret, and the `krakozhia-gcp-credentials` Secret (or manage them with SOPS/KSOPS or External Secrets using [krakozhia/secret.example.yaml](krakozhia/secret.example.yaml) as a template):

```sh
kubectl apply -f deploy/k8s/krakozhia/namespace.yaml
kubectl -n krakozhia create secret generic krakozhia-config \
  --from-literal=KRAKOZHIA_DB_DSN='postgres://krakozhia:CHANGE_ME@postgres.database.svc.cluster.local:5432/krakozhia?sslmode=require' \
  --from-literal=KRAKOZHIA_API_TOKEN="$(openssl rand -hex 32)" \
  --from-literal=KRAKOZHIA_GITHUB_TOKEN='CHANGE_ME_OPTIONAL_READONLY_PAT'
kubectl -n krakozhia create secret generic krakozhia-gcp-credentials \
  --from-file=credentials.json=/path/to/krakozhia-sa-key.json
```

Edit [krakozhia/deployment.yaml](krakozhia/deployment.yaml) to set `KRAKOZHIA_VERTEX_PROJECT`, pin an immutable `sha-<commit>` image tag, and optionally set `KRAKOZHIA_GITHUB_OWNERS` or `KRAKOZHIA_GITHUB_REPOS`, then apply:

```sh
kubectl apply -k deploy/k8s/krakozhia
kubectl -n krakozhia rollout status deploy/krakozhia --timeout=180s
```

To expose `krakozhia` HTTP (`8080`, serving `/mcp`, `/healthz`, and `/metrics`) through Gateway API, copy [krakozhia/httproute.example.yaml](krakozhia/httproute.example.yaml), replace the gateway name and hostname, and apply it. To expose gRPC (`9090`) without L7 proxy stream idle timeouts, apply an L4 `LoadBalancer` Service based on [krakozhia/grpc-lb.example.yaml](krakozhia/grpc-lb.example.yaml), mount a `cert-manager` TLS Secret, and set `KRAKOZHIA_GRPC_TLS_CERT` and `KRAKOZHIA_GRPC_TLS_KEY` (reloaded automatically on handshakes when renewed).

## Verify

```sh
kubectl -n krakozhia get pods,svc
kubectl -n krakozhia port-forward svc/krakozhia 8080:8080 9090:9090 &
curl -fsS http://127.0.0.1:8080/healthz
```

Port `9090` also exposes unauthenticated `grpc.health.v1.Health` alongside `krakozhia.v1.*` gRPC services.

To avoid external TLS SAN mismatches and hairpin routing for in-cluster workers, enable the internal plaintext gRPC listener and the in-process review workflow worker:

1. Set `KRAKOZHIA_GRPC_INTERNAL_LISTEN=:9091` in [krakozhia/deployment.yaml](krakozhia/deployment.yaml) and uncomment the `grpc-internal` container port (`9091`).
2. Add port `9091` (`targetPort: 9091`, TCP) only to the internal `ClusterIP` Service in [krakozhia/service.yaml](krakozhia/service.yaml). Never expose port `9091` on `grpc-lb.example.yaml` because `:9091` binds plaintext HTTP/2 on all container interfaces and sends Bearer tokens unencrypted.
3. Set `KRAKOZHIA_TEMPORAL_ADDRESS` and set `KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER=true` in [krakozhia/deployment.yaml](krakozhia/deployment.yaml) so `krakozhia serve` runs the pure-Go `krakozhia-review-workflow` worker in-process.
4. Run `krakozhia review worker --workflow-worker=false --reviewers agy` on Agy worker pods and `krakozhia review worker --workflow-worker=false --reviewers codex` on Codex worker pods.

After changing the embedding model, run `krakozhia admin reembed` to recompute stored vectors and reset the global rule cache.
