---
name: temporal-observability
description: Static review rules for Temporal Cloud OpenMetrics v1, self-hosted service and SDK metrics, histogram units, deprecated labels, and alert pitfalls. Use when reviewing Temporal metrics, dashboards, or alerts.
---

# Temporal Observability Review Rules

## Temporal Cloud OpenMetrics v1 Cutoff and Rate Rules

- OpenMetrics v0 (`temporal_cloud_v0_*`, mTLS auth) retired on October 5, 2026. Flag any `temporal_cloud_v0_*` metric or mTLS scrape configuration.
- Endpoint: `GET https://metrics.temporal.io/v1/metrics` (HTTPS, Bearer API key, `Metrics Read-Only` role). Limits: `180` requests/hr (`~3/min`, HTTP `429`), max `30k` datapoints per scrape, scrape interval `30s` (`>60s` skips datapoints), scrape timeout `10s`. Require `honor_timestamps: true` (fixed `3m` offset, completed 1-minute window).
- Check `X-Completeness` handling (`complete`, `limited` truncated at `30k`, `unknown` retry).
- `temporal_cloud_v1_*` metrics are pre-computed per-second rates averaged over 1 minute (multiply by `60` for total count). Never wrap `temporal_cloud_v1_*` in `rate()`, `increase()`, `irate()`, or `histogram_quantile()`; use `sum()` across dimensions.
- Pre-calculated percentiles (`p50`, `p95`, `p99`) cannot be accurately aggregated across dimensions.
- `worker_version` is deprecated. Require opt-in labels `temporal_worker_deployment_name` and `temporal_worker_build_id`.
- `temporal_cloud_v1_approximate_backlog_count` resets to `0` on idle queues and can overcount; confirm backlog alerts with schedule-to-start latency.
- `temporal_cloud_v1_total_action_count` is `2x` with a replica.
- Throttle count `> 0` can occur while the 1-minute average `count < limit` due to sub-minute bursts; alert directly on throttle `> 0` for spiky or latency-sensitive workloads.
- `BusyWorkflow` / `ResourceExhausted` lock contention shows in `temporal_cloud_v1_resource_exhausted_error_count` by `operation`; raising APS/RPS/OPS limits does not fix lock contention.

## Self-Hosted Service and SDK Metric Traps

- Frontend health check port is `7233`, not `8080`.
- Histogram units differ by SDK: milliseconds in Core-based SDKs (Rust, TypeScript, Python, .NET) vs seconds in Go and Java. Core exporters add `_total` and unit suffixes only when enabled.
- Gauges have no `_total` suffix (`temporal_num_pollers`, `temporal_worker_task_slots_available`, `temporal_sticky_cache_size`). Flag `_total` appended to gauges.
- `temporal_sticky_cache_total_forced_eviction` exists only in Go and Java SDKs.
- `temporal_worker_task_slots_available` is meaningful only with fixed-size slot suppliers; skip it with resource-based tuning. Slot depletion with low CPU indicates slot config, not host capacity.
- `temporal_workflow_task_execution_failed` counts every failed attempt (not distinct executions); alert on any occurrence of `failure_reason` `NonDeterminismError`, `GrpcMessageTooLarge`, `RequestTooLarge`, and `temporal_activity_execution_failed` `PayloadsTooLarge`.
- `temporal_activity_execution_failed` excludes Local Activity failures in Go and Java (check `temporal_local_activity_execution_failed`).
- Group alerts by `namespace` plus condition tags, and set `for` longer than rolling-restart duration to avoid deploy noise. Exclude scale-to-zero workers from zero-poller alerts.
- Baseline targets: schedule-to-start p99 `>200ms` alert (`>100ms` p95 plot); sync match `<95%` alert (`<99%` plot); poll success `<90%` alert (`<95%` plot); activity success `>95%`; replication lag p95 `<1m`.
- Worker heartbeat default is `60s` (range `1s` to `60s`).
