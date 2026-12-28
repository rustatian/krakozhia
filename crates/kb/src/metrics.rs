//! Prometheus text exposition metrics for HTTP requests and knowledge base counts.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::store::Store;

/// Content-Type header value for Prometheus text exposition format 0.0.4.
pub(crate) const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct HttpMetricKey {
    route: String,
    status: u16,
}

/// In-memory counter registry for HTTP request totals.
#[derive(Default)]
pub struct MetricsRegistry {
    http_requests: Mutex<BTreeMap<HttpMetricKey, u64>>,
}

impl MetricsRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn inc_http(&self, route: &str, status: u16) {
        let key = HttpMetricKey {
            route: route.to_string(),
            status,
        };
        let mut guard = self
            .http_requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard.entry(key).or_insert(0) += 1;
    }

    /// Samples database stats with a bounded timeout and renders Prometheus metrics text.
    pub(crate) async fn render(&self, store: &Store) -> String {
        let stats = tokio::time::timeout(Duration::from_secs(3), store.stats())
            .await
            .ok()
            .and_then(Result::ok);

        let mut out = String::new();
        out.push_str(
            "# HELP krakozhia_http_requests_total Total HTTP requests handled by route and status code.\n\
             # TYPE krakozhia_http_requests_total counter\n",
        );
        let guard = self
            .http_requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (key, count) in guard.iter() {
            out.push_str("krakozhia_http_requests_total{route=\"");
            write_escaped_label_value(&mut out, &key.route);
            let _ = writeln!(out, "\",status=\"{}\"}} {count}", key.status);
        }
        drop(guard);

        out.push_str(
            "# HELP krakozhia_records_total Current stored rows by kind.\n\
             # TYPE krakozhia_records_total gauge\n",
        );
        if let Some(st) = stats {
            let _ = writeln!(
                out,
                "krakozhia_records_total{{kind=\"kb_documents\"}} {}\n\
                 krakozhia_records_total{{kind=\"kb_benchmarks\"}} {}\n\
                 krakozhia_records_total{{kind=\"kb_reviews\"}} {}\n\
                 krakozhia_records_total{{kind=\"kb_review_findings\"}} {}",
                st.kb_documents, st.kb_benchmarks, st.kb_reviews, st.kb_review_findings
            );
        }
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
