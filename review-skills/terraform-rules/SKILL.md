---
name: terraform-rules
description: Static review rules for Terraform and HCL configurations covering version pinning, state safety, GCP and AWS IAM least privilege, network exposure, and resource lifecycle hazards. Use when reviewing Terraform files.
---

# Terraform and HCL Review Rules

## Versioning and State

- Flag missing `required_version` or unpinned `required_providers` version constraints in root modules.
- Flag unpinned registry module calls (missing `version`) and Git module sources tracking floating branches (`?ref=main` or `?ref=master`).
- Flag local state backends or unencrypted, unlocked remote state backends in shared or production environments.
- Flag committing, printing, or logging `terraform show -json` outputs because plan JSON can contain secret values.

## Security and IAM

- Flag overly broad IAM bindings such as `roles/owner`, `roles/editor`, `allUsers`, or `allAuthenticatedUsers` on non-public services, and wildcard `*` actions or resources in IAM policies.
- Flag public database instances (Cloud SQL or RDS) or `0.0.0.0/0` and `::/0` ingress rules without explicit scope and justification.
- Flag hardcoded credentials, tokens, or private keys in `.tf`, `.tfvars`, or `.hcl` files.
- Flag variables carrying passwords, API keys, or secrets that omit `sensitive = true` or fail to source values from a secret manager.

## Lifecycle and Blast Radius

- Flag stateful production resources (databases, storage buckets, KMS keys, persistent disks) missing `prevent_destroy` or provider deletion protection.
- Flag `count` used over dynamic lists or sets where removing an element shifts indices and destroys or recreates unrelated resources. Prefer `for_each` with stable map or set keys.
- Flag implicit dependency races where `depends_on` is needed, and flag replacements of live bindings, certificates, or load balancer resources missing `create_before_destroy` when zero-gap replacement is required.
