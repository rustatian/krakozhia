---
name: terraform-test
description: Static review rules for Terraform native test files (.tftest.hcl and .tftest.json), mock_provider constraints, variable precedence, parallelism, and teardown order. Use when reviewing Terraform tests.
---

# Terraform Test Review Rules

- Use `*_unit_test.tftest.hcl` for `command = plan` tests and `*_integration_test.tftest.hcl` for `command = apply` tests so CI can run them separately.
- Flag unit tests using real (unmocked) providers that omit `command = plan` inside a `run` block, because omitting `command` defaults to `command = apply` and creates real infrastructure.
- For `mock_provider` tests (Terraform 1.7.0+), allow both `command = apply` (the default, which generates synthetic computed attributes without calling cloud APIs) and `command = plan` (which leaves computed attributes unknown unless `override_during = plan` is set).
- Remember that file-level `variables {}` blocks in `.tftest.hcl` override all other variable sources unless a `run` block overrides them locally.
- Flag `module { source = ... }` blocks inside `run` blocks that use `git` or `http` URLs. Test `module` blocks support only local paths and registry modules, and `version` applies only to registry modules.
- Flag `parallel = true` runs (Terraform 1.9.0+) that share mutable state without distinct `state_key` values or separate modules.
- Flag `run` block ordering that breaks reverse-order resource teardown (for example creating objects before the bucket that holds them).
- Verify `expect_failures` lists the exact checkable objects that must fail (for example `var.instance_count`), not unrelated blocks.
- Verify aliased `mock_provider` names match `providers = { ... }` mappings in each `run` block.
- Do not rely on `mock_provider` defaults to verify real cloud API behavior, creation side effects, timing, or computed values that can drift across provider schema versions.
- Flag `-no-cleanup` flags committed into CI test commands.
