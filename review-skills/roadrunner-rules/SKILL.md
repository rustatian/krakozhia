---
name: roadrunner-rules
description: Go test workspace isolation and AWS Lambda HTTP plugin isolation rules for roadrunner-server and temporalio/roadrunner-temporal repositories. Use when reviewing RoadRunner repositories.
---

# RoadRunner Review Rules

- Maintain plugin tests in a separate Go workspace entry (`tests/go.mod`) to isolate them from the main plugin module. Flag test-only dependencies leaking into the root `go.mod` or missing workspace isolation.
- Keep the `aws-lambda` adapter free of direct or transitive dependencies on the RoadRunner HTTP plugin. Small required HTTP helpers should be copied locally instead of introducing a shared module or importing the HTTP plugin.
- When dependencies change across both root `go.mod` and `tests/go.mod`, verify both modules and `go.work` stay consistent.
