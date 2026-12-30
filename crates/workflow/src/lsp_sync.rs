//! Trusted `krakozhia-workflow`-hosted activities preparing and deleting `krakozhia-lsp` workspaces.

use std::sync::Arc;
use std::time::Duration;

use krakozhia_protocol::lsp::{
    LSP_PREPARE_WORKSPACE_PATH, LspWorkspaceDeleteResponse, LspWorkspacePrepareRequest,
    LspWorkspacePrepareResponse, lsp_delete_url, normalize_lsp_base_url,
};
use krakozhia_protocol::temporal::{
    ACTIVITY_DELETE_LSP_WORKSPACE, ACTIVITY_PREPARE_LSP_WORKSPACE, ERR_TYPE_INVALID_INPUT,
};
use krakozhia_protocol::truncate_utf8;
use reqwest::StatusCode;
use reqwest::redirect::Policy;
use temporalio_macros::activities;
use temporalio_sdk::ApplicationFailure;
use temporalio_sdk::activities::{ActivityContext, ActivityError};

const LSP_PREPARE_HTTP_TIMEOUT: Duration = Duration::from_secs(360);
const LSP_DELETE_HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_ERROR_BODY_BYTES: usize = 800;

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
        let http = reqwest::Client::builder()
            .redirect(Policy::none())
            .build()?;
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
                ActivityError::from(std::io::Error::other(format!("lsp prepare http: {err}")))
            })?;

        let status = resp.status();
        if status.is_success() {
            let body = resp.bytes().await.map_err(|err| {
                ActivityError::from(std::io::Error::other(format!(
                    "lsp prepare read body: {err}"
                )))
            })?;
            let parsed =
                serde_json::from_slice::<LspWorkspacePrepareResponse>(&body).map_err(|err| {
                    ActivityError::from(std::io::Error::other(format!(
                        "lsp prepare decode response: {err}"
                    )))
                })?;
            return Ok(Some(parsed));
        }

        let body = resp.text().await.unwrap_or_default();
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
                ActivityError::from(std::io::Error::other(format!("lsp delete http: {err}")))
            })?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if status.is_success() {
            let body = resp.bytes().await.unwrap_or_default();
            return match serde_json::from_slice::<LspWorkspaceDeleteResponse>(&body) {
                Ok(parsed) => Ok(parsed.removed),
                Err(_) => Ok(true),
            };
        }

        let body = resp.text().await.unwrap_or_default();
        Err(classify_http_error("lsp delete", status, &body))
    }
}

fn classify_http_error(op: &str, status: StatusCode, body: &str) -> ActivityError {
    let excerpt = truncate_utf8(body.trim(), MAX_ERROR_BODY_BYTES);
    let detail = format!("{op} returned HTTP {status}: {excerpt}");
    let is_non_retryable = status.is_client_error()
        && !matches!(
            status,
            StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
        );
    if is_non_retryable {
        non_retryable_invalid(detail)
    } else {
        ActivityError::from(std::io::Error::other(detail))
    }
}

fn non_retryable_invalid(detail: String) -> ActivityError {
    ActivityError::application(
        ApplicationFailure::builder(std::io::Error::other(detail))
            .type_name(ERR_TYPE_INVALID_INPUT.to_string())
            .non_retryable(true)
            .build(),
    )
}

#[activities]
impl LspWorkspaceActivities {
    #[activity(name = ACTIVITY_PREPARE_LSP_WORKSPACE)]
    pub async fn prepare_lsp_workspace(
        self: Arc<Self>,
        _ctx: ActivityContext,
        req: LspWorkspacePrepareRequest,
    ) -> Result<Option<LspWorkspacePrepareResponse>, ActivityError> {
        self.send_prepare(&req).await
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
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    use super::*;

    async fn serve_one(
        status_line: &'static str,
        body: &'static str,
    ) -> (String, oneshot::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req_buf = [0u8; 4096];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = head.lines().next().unwrap_or("").to_string();
                let _ = tx.send(first_line);
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        (format!("http://{addr}"), rx)
    }

    #[test]
    fn new_rejects_invalid_scheme() {
        assert!(LspWorkspaceActivities::new(None).is_ok());
        assert!(LspWorkspaceActivities::new(Some("   ".to_string())).is_ok());
        assert!(LspWorkspaceActivities::new(Some("ftp://lsp:8081".to_string())).is_err());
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

        for status_line in [
            "408 Request Timeout",
            "429 Too Many Requests",
            "503 Service Unavailable",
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
                !err_dbg.contains("non_retryable: true"),
                "{status_line} must be retryable, got {err_dbg}"
            );
        }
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

        for status_line in [
            "408 Request Timeout",
            "429 Too Many Requests",
            "503 Service Unavailable",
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
                !err_dbg.contains("non_retryable: true"),
                "{status_line} must be retryable, got {err_dbg}"
            );
        }
    }
}
