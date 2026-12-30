//! Trusted `krakozhia-workflow`-hosted activities preparing and deleting `krakozhia-lsp` workspaces.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use krakozhia_protocol::lsp::{
    LSP_PREPARE_WORKSPACE_PATH, LspWorkspaceDeleteResponse, LspWorkspacePrepareRequest,
    LspWorkspacePrepareResponse, lsp_delete_url, normalize_lsp_base_url,
};
use krakozhia_protocol::temporal::{ACTIVITY_DELETE_LSP_WORKSPACE, ACTIVITY_PREPARE_LSP_WORKSPACE};
use temporalio_macros::activities;
use temporalio_sdk::activities::{ActivityContext, ActivityError};

use crate::internal_http::{
    MAX_ERROR_BODY_BYTES, build_no_redirect_client, classify_http_error, non_retryable_invalid,
    read_bounded_body,
};
use crate::review::payload_gate::MAX_PAYLOAD_GATE_BYTES;

pub(crate) const LSP_PREPARE_HTTP_TIMEOUT: Duration = Duration::from_secs(360);
pub(crate) const LSP_DELETE_HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const LSP_PREPARE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const LSP_DELETE_MAX_BODY_BYTES: usize = 16 * 1024;

/// Trusted activity host registered alongside `ReviewWorkflow` on `WORKFLOW_QUEUE`.
pub struct LspWorkspaceActivities {
    http: reqwest::Client,
    lsp_base_url: Option<String>,
}

impl LspWorkspaceActivities {
    /// Creates an LSP workspace activity host; `None` disables outbound HTTP calls cleanly.
    pub fn new(lsp_base_url: Option<String>) -> anyhow::Result<Self> {
        let cleaned = match lsp_base_url
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty())
        {
            Some(url) => Some(normalize_lsp_base_url(&url)?),
            None => None,
        };
        let http = build_no_redirect_client(None)?;
        Ok(Self {
            http,
            lsp_base_url: cleaned,
        })
    }

    pub(crate) async fn send_prepare(
        &self,
        req: &LspWorkspacePrepareRequest,
    ) -> Result<Option<LspWorkspacePrepareResponse>, ActivityError> {
        let Some(base_url) = self.lsp_base_url.as_deref() else {
            return Ok(None);
        };
        let url = format!("{base_url}{LSP_PREPARE_WORKSPACE_PATH}");
        let resp = self
            .http
            .post(&url)
            .timeout(LSP_PREPARE_HTTP_TIMEOUT)
            .json(req)
            .send()
            .await
            .map_err(|err| {
                ActivityError::from(io::Error::other(format!(
                    "lsp prepare http: {}",
                    err.without_url()
                )))
            })?;

        let status = resp.status();
        if status.is_success() {
            let body = read_bounded_body(resp, MAX_PAYLOAD_GATE_BYTES, false)
                .await
                .map_err(|err| {
                    ActivityError::from(io::Error::other(format!("lsp prepare read body: {err}")))
                })?;
            let parsed =
                serde_json::from_slice::<LspWorkspacePrepareResponse>(&body).map_err(|err| {
                    ActivityError::from(io::Error::other(format!(
                        "lsp prepare decode response: {err}"
                    )))
                })?;
            return Ok(Some(parsed));
        }

        let body_bytes = read_bounded_body(resp, MAX_ERROR_BODY_BYTES, true)
            .await
            .unwrap_or_default();
        let body = String::from_utf8_lossy(&body_bytes);
        Err(classify_http_error("lsp prepare", status, &body))
    }

    pub(crate) async fn send_delete(&self, review_id: &str) -> Result<bool, ActivityError> {
        let Some(base_url) = self.lsp_base_url.as_deref() else {
            return Ok(false);
        };
        let url = lsp_delete_url(base_url, review_id)
            .map_err(|err| non_retryable_invalid(format!("lsp delete invalid review id: {err}")))?;
        let resp = self
            .http
            .delete(&url)
            .timeout(LSP_DELETE_HTTP_TIMEOUT)
            .send()
            .await
            .map_err(|err| {
                ActivityError::from(io::Error::other(format!(
                    "lsp delete http: {}",
                    err.without_url()
                )))
            })?;

        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if status.is_success() {
            let body = read_bounded_body(resp, LSP_DELETE_MAX_BODY_BYTES, false)
                .await
                .unwrap_or_default();
            return match serde_json::from_slice::<LspWorkspaceDeleteResponse>(&body) {
                Ok(parsed) => Ok(parsed.removed),
                Err(_) => Ok(true),
            };
        }

        let body_bytes = read_bounded_body(resp, MAX_ERROR_BODY_BYTES, true)
            .await
            .unwrap_or_default();
        let body = String::from_utf8_lossy(&body_bytes);
        Err(classify_http_error("lsp delete", status, &body))
    }
}

#[activities]
impl LspWorkspaceActivities {
    #[activity(name = ACTIVITY_PREPARE_LSP_WORKSPACE)]
    pub async fn prepare_lsp_workspace(
        self: Arc<Self>,
        ctx: ActivityContext,
        req: LspWorkspacePrepareRequest,
    ) -> Result<Option<LspWorkspacePrepareResponse>, ActivityError> {
        let hb_ctx = ctx.clone();
        let hb_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(LSP_PREPARE_HEARTBEAT_INTERVAL);
            loop {
                ticker.tick().await;
                let _ = hb_ctx.record_heartbeat("preparing lsp workspace").await;
            }
        });
        let result = tokio::select! {
            res = self.send_prepare(&req) => res,
            () = ctx.cancelled() => Err(ActivityError::cancelled()),
        };
        hb_task.abort();
        let _ = hb_task.await;
        result
    }

    #[activity(name = ACTIVITY_DELETE_LSP_WORKSPACE)]
    pub async fn delete_lsp_workspace(
        self: Arc<Self>,
        _ctx: ActivityContext,
        review_id: String,
    ) -> Result<bool, ActivityError> {
        self.send_delete(&review_id).await
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;
    use crate::internal_http::test_http::serve_one;

    #[test]
    fn new_rejects_invalid_scheme() {
        assert!(LspWorkspaceActivities::new(None).is_ok());
        assert!(LspWorkspaceActivities::new(Some("   ".to_string())).is_ok());
        assert!(LspWorkspaceActivities::new(Some("ftp://lsp:8090".to_string())).is_err());
    }

    #[tokio::test]
    async fn send_prepare_classifies_none_200_decode_error_400_408_429_and_503() {
        let req = LspWorkspacePrepareRequest {
            review_id: "rev_1".to_string(),
            revision: 1,
            snapshot_key: "reviews/rev_1/rev-1-a.tar.zst".to_string(),
            ..Default::default()
        };

        let disabled = LspWorkspaceActivities::new(None).unwrap();
        assert_eq!(disabled.send_prepare(&req).await.unwrap(), None);

        let (ok_url, ok_rx) = serve_one(
            "200 OK",
            r#"{"workspace_id":"rev_1","revision":1,"total_diagnostics":0}"#,
        )
        .await;
        let ok_client = LspWorkspaceActivities::new(Some(ok_url)).unwrap();
        let parsed = ok_client.send_prepare(&req).await.unwrap().unwrap();
        assert_eq!(parsed.workspace_id, "rev_1");
        assert_eq!(
            ok_rx.await.unwrap(),
            "POST /internal/workspaces/prepare HTTP/1.1"
        );

        let (malformed_url, _) = serve_one("200 OK", "not-json").await;
        let malformed_err = format!(
            "{:?}",
            LspWorkspaceActivities::new(Some(malformed_url))
                .unwrap()
                .send_prepare(&req)
                .await
                .unwrap_err()
        );
        assert!(malformed_err.contains("lsp prepare decode response"));
        assert!(!malformed_err.contains("non_retryable: true"));

        let (bad_url, _) = serve_one("400 Bad Request", "invalid snapshot key").await;
        let bad_err = format!(
            "{:?}",
            LspWorkspaceActivities::new(Some(bad_url))
                .unwrap()
                .send_prepare(&req)
                .await
                .unwrap_err()
        );
        assert!(bad_err.contains("InvalidInput") && bad_err.contains("non_retryable: true"));

        for (status_line, code) in [
            ("408 Request Timeout", "408"),
            ("429 Too Many Requests", "429"),
            ("503 Service Unavailable", "503"),
        ] {
            let (url, _) = serve_one(status_line, "retry").await;
            let err_dbg = format!(
                "{:?}",
                LspWorkspaceActivities::new(Some(url))
                    .unwrap()
                    .send_prepare(&req)
                    .await
                    .unwrap_err()
            );
            assert!(
                err_dbg.contains(code),
                "{status_line} must mention {code}, got {err_dbg}"
            );
            assert!(
                !err_dbg.contains("non_retryable: true"),
                "{status_line} must be retryable, got {err_dbg}"
            );
        }

        // Transport errors omit the request URL.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = listener.local_addr().unwrap();
        drop(listener);
        let dead_err = format!(
            "{:?}",
            LspWorkspaceActivities::new(Some(format!("http://{dead_addr}")))
                .unwrap()
                .send_prepare(&req)
                .await
                .unwrap_err()
        );
        assert!(!dead_err.contains("http://"), "got {dead_err}");
    }

    #[tokio::test]
    async fn send_delete_handles_validation_404_2xx_and_error_classification() {
        let disabled = LspWorkspaceActivities::new(None).unwrap();
        assert!(!disabled.send_delete("rev_1").await.unwrap());

        let invalid_client =
            LspWorkspaceActivities::new(Some("http://127.0.0.1:9".to_string())).unwrap();
        let invalid_err = format!(
            "{:?}",
            invalid_client.send_delete("../bad").await.unwrap_err()
        );
        assert!(
            invalid_err.contains("InvalidInput") && invalid_err.contains("non_retryable: true")
        );

        let (nf_url, nf_rx) = serve_one("404 Not Found", "").await;
        assert!(
            !LspWorkspaceActivities::new(Some(nf_url))
                .unwrap()
                .send_delete("rev_1")
                .await
                .unwrap()
        );
        assert_eq!(
            nf_rx.await.unwrap(),
            "DELETE /internal/workspaces/rev_1 HTTP/1.1"
        );

        let delete_cases = [
            (r#"{"workspace_id":"rev_1","removed":true}"#, true),
            (r#"{"workspace_id":"rev_1","removed":false}"#, false),
            ("", true),
            ("malformed", true),
        ];
        for (body, expected) in delete_cases {
            let (url, _) = serve_one("200 OK", body).await;
            let removed = LspWorkspaceActivities::new(Some(url))
                .unwrap()
                .send_delete("rev_1")
                .await
                .unwrap();
            assert_eq!(removed, expected, "body={body}");
        }

        let (bad_url, _) = serve_one("400 Bad Request", "bad id").await;
        let bad_err = format!(
            "{:?}",
            LspWorkspaceActivities::new(Some(bad_url))
                .unwrap()
                .send_delete("rev_1")
                .await
                .unwrap_err()
        );
        assert!(bad_err.contains("InvalidInput") && bad_err.contains("non_retryable: true"));

        for (status_line, code) in [
            ("408 Request Timeout", "408"),
            ("429 Too Many Requests", "429"),
            ("503 Service Unavailable", "503"),
        ] {
            let (url, _) = serve_one(status_line, "retry").await;
            let err_dbg = format!(
                "{:?}",
                LspWorkspaceActivities::new(Some(url))
                    .unwrap()
                    .send_delete("rev_1")
                    .await
                    .unwrap_err()
            );
            assert!(
                err_dbg.contains(code),
                "{status_line} must mention {code}, got {err_dbg}"
            );
            assert!(
                !err_dbg.contains("non_retryable: true"),
                "{status_line} must be retryable, got {err_dbg}"
            );
        }
    }
}
