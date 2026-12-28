//! Trusted `krakozhia-workflow`-hosted activity syncing structured review snapshots to `krakozhia-kb`.

use std::sync::Arc;
use std::time::Duration;

use krakozhia_protocol::kb::{KB_REVIEW_SYNC_PATH, KbReviewSyncPayload, KbReviewSyncResponse};
use krakozhia_protocol::temporal::{ACTIVITY_SYNC_REVIEW_TO_KB, ERR_TYPE_INVALID_INPUT};
use krakozhia_protocol::truncate_utf8;
use reqwest::StatusCode;
use reqwest::redirect::Policy;
use temporalio_macros::activities;
use temporalio_sdk::ApplicationFailure;
use temporalio_sdk::activities::{ActivityContext, ActivityError};

const KB_SYNC_HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_ERROR_BODY_BYTES: usize = 800;

/// Trusted activity host registered alongside `ReviewWorkflow` on `WORKFLOW_QUEUE`.
///
/// Reviewer worker pods on `REVIEW_WORKER_QUEUE` never receive KB URLs or credentials.
pub struct KbSyncActivities {
    http: reqwest::Client,
    kb_base_url: Option<String>,
}

impl KbSyncActivities {
    /// Creates a trusted KB sync activity host; `None` disables outbound HTTP sync cleanly.
    pub fn new(kb_base_url: Option<String>) -> Result<Self, reqwest::Error> {
        let cleaned = kb_base_url
            .map(|url| url.trim().trim_end_matches('/').to_string())
            .filter(|url| !url.is_empty());
        let http = reqwest::Client::builder()
            .timeout(KB_SYNC_HTTP_TIMEOUT)
            .redirect(Policy::none())
            .build()?;
        Ok(Self {
            http,
            kb_base_url: cleaned,
        })
    }

    pub(crate) async fn send_sync(
        &self,
        payload: &KbReviewSyncPayload,
    ) -> Result<Option<String>, ActivityError> {
        let Some(base_url) = self.kb_base_url.as_deref() else {
            return Ok(None);
        };
        let url = format!("{base_url}{KB_REVIEW_SYNC_PATH}");
        let resp = self
            .http
            .post(&url)
            .json(payload)
            .send()
            .await
            .map_err(|err| {
                ActivityError::from(std::io::Error::other(format!("kb sync http: {err}")))
            })?;

        let status = resp.status();
        if status.is_success() {
            let body = resp.bytes().await.unwrap_or_default();
            return match serde_json::from_slice::<KbReviewSyncResponse>(&body) {
                Ok(parsed) => {
                    let slug = parsed.project_slug.trim();
                    if slug.is_empty() {
                        Ok(None)
                    } else {
                        Ok(Some(slug.to_string()))
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed to decode krakozhia-kb review sync response"
                    );
                    Ok(None)
                }
            };
        }
        let body = resp.text().await.unwrap_or_default();
        let trimmed = body.trim();
        let excerpt = truncate_utf8(trimmed, MAX_ERROR_BODY_BYTES);
        let detail = format!("kb sync returned HTTP {status}: {excerpt}");
        let is_non_retryable = status.is_client_error()
            && !matches!(
                status,
                StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
            );
        if is_non_retryable {
            return Err(ActivityError::application(
                ApplicationFailure::builder(std::io::Error::other(detail))
                    .type_name(ERR_TYPE_INVALID_INPUT.to_string())
                    .non_retryable(true)
                    .build(),
            ));
        }
        Err(ActivityError::from(std::io::Error::other(detail)))
    }
}

#[activities]
impl KbSyncActivities {
    #[activity(name = ACTIVITY_SYNC_REVIEW_TO_KB)]
    pub async fn sync_review_to_kb(
        self: Arc<Self>,
        _ctx: ActivityContext,
        payload: KbReviewSyncPayload,
    ) -> Result<Option<String>, ActivityError> {
        self.send_sync(&payload).await
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    async fn serve_one(status_line: &'static str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req_buf = [0u8; 4096];
                let _ = sock.read(&mut req_buf).await;
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn send_sync_classifies_none_200_400_408_429_and_500() {
        let payload = KbReviewSyncPayload::default();

        // Disabled URL is a clean no-op.
        let disabled = KbSyncActivities::new(None).unwrap();
        assert_eq!(disabled.send_sync(&payload).await.unwrap(), None);

        // HTTP 200 returns the canonical project_slug when non-empty.
        let ok_url = serve_one(
            "200 OK",
            r#"{"review_id":"rev-1","project_slug":"benchmarks","revisions_synced":1,"audits_synced":1,"findings_synced":2,"embedded_findings":2}"#,
        )
        .await;
        let ok_client = KbSyncActivities::new(Some(ok_url)).unwrap();
        assert_eq!(
            ok_client.send_sync(&payload).await.unwrap(),
            Some("benchmarks".to_string())
        );

        // HTTP 200 with empty, whitespace, partial, malformed, or empty body returns None.
        for body in [
            r#"{"review_id":"rev-1","project_slug":"","revisions_synced":0,"audits_synced":0,"findings_synced":0,"embedded_findings":0}"#,
            r#"{"review_id":"rev-1","project_slug":"   ","revisions_synced":0,"audits_synced":0,"findings_synced":0,"embedded_findings":0}"#,
            r#"{"review_id":"rev-1","project_slug":"benchmarks"}"#,
            "not-json",
            "",
        ] {
            let url = serve_one("200 OK", body).await;
            let client = KbSyncActivities::new(Some(url)).unwrap();
            assert_eq!(client.send_sync(&payload).await.unwrap(), None, "{body}");
        }

        // HTTP 400 is non-retryable ApplicationFailure.
        let bad_url = serve_one("400 Bad Request", "invalid review id").await;
        let bad_client = KbSyncActivities::new(Some(bad_url)).unwrap();
        let bad_err = format!("{:?}", bad_client.send_sync(&payload).await.unwrap_err());
        assert!(bad_err.contains("InvalidInput") && bad_err.contains("non_retryable: true"));

        // HTTP 408 and 429 remain retryable.
        for status_line in [
            "408 Request Timeout",
            "429 Too Many Requests",
            "503 Service Unavailable",
        ] {
            let url = serve_one(status_line, "try again").await;
            let client = KbSyncActivities::new(Some(url)).unwrap();
            let err_dbg = format!("{:?}", client.send_sync(&payload).await.unwrap_err());
            assert!(
                !err_dbg.contains("non_retryable: true"),
                "{status_line} must be retryable, got {err_dbg}"
            );
        }
    }
}
