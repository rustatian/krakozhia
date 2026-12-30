---
name: dashboarding
description: Static review rules for Grafana dashboard JSON, API push payloads, 24-column gridPos layouts, units, template variables, transformations, links, and annotations. Use when reviewing Grafana dashboards.
---

# Grafana Dashboard Review Rules

- Verify root dashboard fields include a short stable `uid`, `schemaVersion: 41` (for Grafana 11+), valid `time.from`/`time.to`, valid `refresh` (`"30s"`, `"1m"`, `"5m"`, or `""`), `templating`, `annotations`, and `panels`.
- Verify API push payloads for `POST /api/dashboards/db` wrap the dashboard object as `{"dashboard": {...}, "folderUid": "...", "overwrite": true, "message": "..."}` and contain valid JSON.
- Verify panel `gridPos` uses the 24-column grid (`x + w <= 24`, `w <= 24`). Flag overlapping panels or widths exceeding 24.
- Verify each panel defines `id`, `type`, `title`, `gridPos`, `datasource` (`type` and `uid`), `targets` (`expr`, `legendFormat`, `refId`), and `fieldConfig` (`defaults.unit`, `defaults.thresholds.mode`, and `steps` starting with a `null` base threshold).
- Verify standard Grafana unit IDs (`reqps`, `ops`, `Bps`, `percentunit` for `0.0` to `1.0` ratios, `bytes` vs `decbytes`, `ms`/`s`, `dtdurationms`, `short`, `none`). Flag `percent` used on `0.0` to `1.0` ratio metrics instead of `percentunit`.
- Flag `=` instead of `=~` in PromQL/LogQL matchers that reference template variables with `multi: true` or `includeAll: true`, because multi-value variables expand to regex OR (`a|b`).
- Verify transformation IDs are valid (`merge`, `organize`, `renameByRegex`, `calculateField`, `filterByValue`, `filterByRefId`, `groupBy`, `sortBy`, `limit`, `labelsToFields`, `seriesToRows`, `partitionByValues`), `calculateField` division avoids zero-value errors, and `organize` `renameByName`/`excludeByName` keys match data frame field names (such as `Time`, `Value`, `Value #A`, or column names). Use `filterByRefId` to filter by query `refId`.
- Verify data links use valid Grafana variables (`${__value.raw}`, `${__field.labels.<name>}`, `${__url_time_range}`, `${__all_variables}`, `${<var>:queryparam}`, `${__from}`, `${__to}` in Unix ms). Verify Prometheus/Loki annotations include `datasource`, `expr`, `name`, `iconColor`, `titleFormat` (plus `step` for Prometheus and `textFormat` for Loki).
