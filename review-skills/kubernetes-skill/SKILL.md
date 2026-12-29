---
name: kubernetes-skill
description: Review rules for Kubernetes Pod Security Standards restricted fields, resource sizing, probes, PDB, NetworkPolicy, and ArgoCD/Flux GitOps gotchas. Use when reviewing Kubernetes manifests.
---

# Kubernetes Review Rules

- Flag deprecated `apiVersion` values: use `networking.k8s.io/v1` (Ingress, NetworkPolicy), `gateway.networking.k8s.io/v1`, `autoscaling/v2`, `policy/v1` (PDB), `batch/v1` (Job, CronJob), `discovery.k8s.io/v1`, `flowcontrol.apiserver.k8s.io/v1`, `rbac.authorization.k8s.io/v1`, `storage.k8s.io/v1`, and `admissionregistration.k8s.io/v1`.
- Enforce Pod Security Standards `restricted`: `automountServiceAccountToken: false` (unless API access is required), `runAsNonRoot: true`, `seccompProfile.type: RuntimeDefault`, `allowPrivilegeEscalation: false`, `readOnlyRootFilesystem: true` (with writable `emptyDir` mounts for `/tmp` or cache paths), and `capabilities.drop: ["ALL"]`.
- Flag `:latest` or mutable container image tags; require immutable tags or digests.
- Require `resources.requests.cpu`, `resources.requests.memory`, and `resources.limits.memory`. Flag `resources.limits.cpu` because it causes CFS throttling unless strict multi-tenant CPU isolation requires it.
- Flag `livenessProbe` pointing at slow or downstream dependency checks (cascading restart risk). Verify `startupProbe`, `readinessProbe`, and `livenessProbe` serve distinct roles.
- For replicated services, check for a `policy/v1` `PodDisruptionBudget` whose `spec.selector` matches pod template labels (`spec.selector` is immutable).
- Verify `Service.spec.selector`, `NetworkPolicy.spec.podSelector`, and `containerPort`/`targetPort` align across manifests.
- For default-deny egress `NetworkPolicy` (`policyTypes: ["Ingress", "Egress"]`), verify explicit DNS egress on both `UDP` and `TCP` port `53`.
- Flag plaintext Secrets committed to Git (expect SOPS or an external secret operator).
- Argo CD: sync waves order resources only within one sync operation, not across separate Applications. Flag broad `ignoreDifferences`, non-idempotent hook Jobs missing deletion policies, and broad auto-prune on bootstrap layers.
- Flux: verify `dependsOn` ordering across `Kustomization` CRs and check Helm remediation settings.
