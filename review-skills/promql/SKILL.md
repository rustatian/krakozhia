---
name: promql
description: Static review rules for PromQL queries, alerting rules, recording rules, classic and native histogram_quantile, divide-by-zero guards, and cardinality hygiene. Use when reviewing Prometheus or Mimir rules and alerts.
---

# PromQL Review Rules

- Require range vectors in `rate()` and `increase()` to be at least `4x` the scrape interval (for a `60s` scrape, minimum `[5m]`).
- Aggregate after `rate()`, never before (`sum by (...) (rate(metric[5m]))`, never `rate(sum(metric)[5m])`).
- Use `rate()` for dashboards and alerting. Flag `irate()` in alerting rules because it inspects only the last two samples.
- Classic `histogram_quantile()` must include `by (le)` (plus any grouping labels, for example `by (le, service)`). Missing `by (le)` yields `NaN` or wrong quantiles.
- Native histograms (Prometheus `2.40+`) omit the `_bucket` suffix and `by (le)`.
- Guard denominators against divide-by-zero with `(denominator > 0)`.
- Check absence and staleness handling: `absent(...)` for missing metrics, `changes(...[5m]) == 0` for stale exporters, `count_over_time(...[5m]) > 0` for window presence.
- Recording rule naming: `<aggregation_level>:<metric_name>:<operation_and_window>` (for example `job:http_requests_total:rate5m`, `job:http_errors:ratio5m`).
- SLO burn-rate math: `(sum(rate(err[1h])) / sum(rate(req[1h]))) / (1 - target)`.
- Flag unbounded high-cardinality labels (such as `user_id`, request IDs, or raw paths) without scrape-time dropping.
- For distinct label counts, use `count(count(metric) by (label)) by ()`.
