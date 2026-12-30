//! Prometheus text exposition metrics for `krakozhia-lsp`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};

/// Content-Type header value for Prometheus text exposition format 0.0.4.
pub(crate) const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct HttpMetricKey {
    route: String,
    status: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ToolMetricKey {
    tool: String,
    outcome: String,
}

#[derive(Default)]
struct MetricCounters {
    http_requests: BTreeMap<HttpMetricKey, u64>,
    prepare_outcomes: BTreeMap<String, u64>,
    tool_calls: BTreeMap<ToolMetricKey, u64>,
    diagnostics_by_tool: BTreeMap<String, u64>,
}

/// In-memory counter registry rendered on `GET /metrics`.
#[derive(Default)]
pub struct MetricsRegistry {
    counters: Mutex<MetricCounters>,
}

impl MetricsRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn inc_http(&self, route: &str, status: u16) {
        let mut guard = self.counters.lock().unwrap_or_else(PoisonError::into_inner);
        *guard
            .http_requests
            .entry(HttpMetricKey {
                route: route.to_string(),
                status,
            })
            .or_insert(0) += 1;
    }

    pub(crate) fn inc_prepare(&self, outcome: &str) {
        let mut guard = self.counters.lock().unwrap_or_else(PoisonError::into_inner);
        *guard
            .prepare_outcomes
            .entry(outcome.to_string())
            .or_insert(0) += 1;
    }

    pub(crate) fn inc_tool_call(&self, tool: &str, outcome: &str) {
        let mut guard = self.counters.lock().unwrap_or_else(PoisonError::into_inner);
        *guard
            .tool_calls
            .entry(ToolMetricKey {
                tool: tool.to_string(),
                outcome: outcome.to_string(),
            })
            .or_insert(0) += 1;
    }

    pub(crate) fn add_diagnostics(&self, tool: &str, count: u64) {
        if count == 0 {
            return;
        }
        let mut guard = self.counters.lock().unwrap_or_else(PoisonError::into_inner);
        *guard
            .diagnostics_by_tool
            .entry(tool.to_string())
            .or_insert(0) += count;
    }

    pub(crate) fn render(&self, active_workspaces: usize, running_servers: usize) -> String {
        let guard = self.counters.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out = String::new();

        out.push_str(
            "# HELP krakozhia_lsp_http_requests_total Total HTTP requests handled by route and status code.\n\
             # TYPE krakozhia_lsp_http_requests_total counter\n",
        );
        for (key, count) in &guard.http_requests {
            out.push_str("krakozhia_lsp_http_requests_total{route=\"");
            write_escaped_label_value(&mut out, &key.route);
            let _ = writeln!(out, "\",status=\"{}\"}} {count}", key.status);
        }

        out.push_str(
            "# HELP krakozhia_lsp_prepare_total Total workspace prepare operations by outcome.\n\
             # TYPE krakozhia_lsp_prepare_total counter\n",
        );
        for (outcome, count) in &guard.prepare_outcomes {
            out.push_str("krakozhia_lsp_prepare_total{outcome=\"");
            write_escaped_label_value(&mut out, outcome);
            let _ = writeln!(out, "\"}} {count}");
        }

        out.push_str(
            "# HELP krakozhia_lsp_tool_calls_total Total MCP tool calls by tool and outcome.\n\
             # TYPE krakozhia_lsp_tool_calls_total counter\n",
        );
        for (key, count) in &guard.tool_calls {
            out.push_str("krakozhia_lsp_tool_calls_total{tool=\"");
            write_escaped_label_value(&mut out, &key.tool);
            out.push_str("\",outcome=\"");
            write_escaped_label_value(&mut out, &key.outcome);
            let _ = writeln!(out, "\"}} {count}");
        }

        out.push_str(
            "# HELP krakozhia_lsp_diagnostics_total Total static diagnostics emitted by tool.\n\
             # TYPE krakozhia_lsp_diagnostics_total counter\n",
        );
        for (tool, count) in &guard.diagnostics_by_tool {
            out.push_str("krakozhia_lsp_diagnostics_total{tool=\"");
            write_escaped_label_value(&mut out, tool);
            let _ = writeln!(out, "\"}} {count}");
        }

        let _ = writeln!(
            out,
            "# HELP krakozhia_lsp_workspaces_active Active workspaces held in memory.\n\
             # TYPE krakozhia_lsp_workspaces_active gauge\n\
             krakozhia_lsp_workspaces_active {active_workspaces}\n\
             # HELP krakozhia_lsp_servers_running Running LSP server child processes.\n\
             # TYPE krakozhia_lsp_servers_running gauge\n\
             krakozhia_lsp_servers_running {running_servers}"
        );
        out
    }
}

fn write_escaped_label_value(out: &mut String, raw: &str) {
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
}
