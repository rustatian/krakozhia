//! Trusted `krakozhia-workflow`-hosted activity syncing structured review snapshots to `krakozhia-kb`.

use std::sync::Arc;
use std::time::Duration;

use krakozhia_protocol::kb::{KB_REVIEW_SYNC_PATH, KbReviewSyncPayload, KbReviewSyncResponse};
use krakozhia_protocol::temporal::ACTIVITY_SYNC_REVIEW_TO_KB;
use temporalio_macros::activities;
use temporalio_sdk::activities::{ActivityContext, ActivityError};

use crate::internal_http::{
    MAX_ERROR_BODY_BYTES, build_no_redirect_client, classify_http_error, read_bounded_body,
};

const KB_SYNC_HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const KB_SYNC_MAX_RESPONSE_BYTES: usize = 64 * 1024;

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
        let http = build_no_redirect_client(Some(KB_SYNC_HTTP_TIMEOUT))?;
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
                ActivityError::from(std::io::Error::other(format!(
                    "kb sync http: {}",
                    err.without_url()
                )))
            })?;

        let status = resp.status();
        if status.is_success() {
            let body = read_bounded_body(resp, KB_SYNC_MAX_RESPONSE_BYTES, false)
                .await
                .unwrap_or_default();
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
        let body_bytes = read_bounded_body(resp, MAX_ERROR_BODY_BYTES, true)
            .await
            .unwrap_or_default();
        let body = String::from_utf8_lossy(&body_bytes);
        Err(classify_http_error("kb sync", status, &body))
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
    use super::*;
    use crate::internal_http::test_http::serve_one;

    #[tokio::test]
    async fn send_sync_classifies_none_200_400_408_429_and_500() {
        let payload = KbReviewSyncPayload::default();

        // Disabled URL is a clean no-op.
        let disabled = KbSyncActivities::new(None).unwrap();
        assert_eq!(disabled.send_sync(&payload).await.unwrap(), None);

        // HTTP 200 returns the canonical project_slug when non-empty.
        let (ok_url, _) = serve_one(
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
            let (url, _) = serve_one("200 OK", body).await;
            let client = KbSyncActivities::new(Some(url)).unwrap();
            assert_eq!(client.send_sync(&payload).await.unwrap(), None, "{body}");
        }

        // HTTP 400 is non-retryable ApplicationFailure.
        let (bad_url, _) = serve_one("400 Bad Request", "invalid review id").await;
        let bad_client = KbSyncActivities::new(Some(bad_url)).unwrap();
        let bad_err = format!("{:?}", bad_client.send_sync(&payload).await.unwrap_err());
        assert!(bad_err.contains("InvalidInput") && bad_err.contains("non_retryable: true"));

        // HTTP 408 and 429 remain retryable.
        for status_line in [
            "408 Request Timeout",
            "429 Too Many Requests",
            "503 Service Unavailable",
        ] {
            let (url, _) = serve_one(status_line, "try again").await;
            let client = KbSyncActivities::new(Some(url)).unwrap();
            let err_dbg = format!("{:?}", client.send_sync(&payload).await.unwrap_err());
            assert!(
                !err_dbg.contains("non_retryable: true"),
                "{status_line} must be retryable, got {err_dbg}"
            );
        }
    }
}
