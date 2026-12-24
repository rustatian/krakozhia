//! HTTP client talking to `krakozhia-server` `/api/v1/*` endpoints.

use std::time::Duration;

use futures::future::BoxFuture;
use krakozhia_api::error::{ErrorCode, ErrorEnvelope};
use krakozhia_api::types::{
    AuditContextResponse, CompleteAuditRunRequest, FailAuditRunRequest, InjectedContextItem,
    MAX_HTTP_BODY_BYTES, ReviewAuditDetailResponse, ReviewAuditPromptPhase, ReviewAuditRun,
    ReviewSkillDetail, UpdateAuditRunStatusRequest,
};
use krakozhia_api::url::encode_path_segment;
use reqwest::{Client, Response, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;

use crate::skills::{SkillCacheError, SkillFetcher};

/// Error returned by `ServerClient`.
#[derive(Debug, Error)]
pub enum ApiClientError {
    /// Server returned an HTTP error status.
    #[error("HTTP {status}: {message}")]
    Http {
        /// HTTP status code.
        status: u16,
        /// Optional structured API error code.
        code: Option<ErrorCode>,
        /// Redacted error message.
        message: String,
    },
    /// Response exceeded the 64 MiB limit.
    #[error("response body exceeds {MAX_HTTP_BODY_BYTES} bytes")]
    ResponseTooLarge,
    /// Network or TLS transport failure.
    #[error("{0}")]
    Transport(#[from] reqwest::Error),
    /// JSON decoding failure.
    #[error("{0}")]
    Json(#[from] serde_json::Error),
}

impl ApiClientError {
    /// Returns true when the server returned HTTP 404 or `not_found`.
    pub fn is_not_found(&self) -> bool {
        matches!(
            self,
            Self::Http { status: 404, .. }
                | Self::Http {
                    code: Some(ErrorCode::NotFound),
                    ..
                }
        )
    }

    /// Returns true when the server rejected credentials (`401` or `403`).
    pub fn is_auth_error(&self) -> bool {
        matches!(
            self,
            Self::Http {
                status: 401 | 403,
                ..
            }
        )
    }

    /// Returns true when the server returned HTTP 409 or `conflict`.
    pub fn is_conflict(&self) -> bool {
        matches!(
            self,
            Self::Http { status: 409, .. }
                | Self::Http {
                    code: Some(ErrorCode::Conflict),
                    ..
                }
        )
    }

    /// Returns true when the failure is deterministic client input, conflict, or missing resource.
    pub fn is_invalid_input(&self) -> bool {
        matches!(
            self,
            Self::Http {
                status: 400 | 404 | 409,
                ..
            } | Self::Http {
                code: Some(ErrorCode::InvalidArgument | ErrorCode::NotFound | ErrorCode::Conflict),
                ..
            }
        )
    }
}

#[derive(Serialize)]
struct RecordAuditPromptBody<'a> {
    node_key: &'a str,
    phase: ReviewAuditPromptPhase,
    prompt_md: &'a str,
    injected_context: &'a [InjectedContextItem],
}

/// Async HTTP/JSON client for `krakozhia-server` with gzip and 64 MiB response caps.
#[derive(Clone)]
pub struct ServerClient {
    base_url: String,
    http: Client,
}

impl ServerClient {
    /// Creates a new `ServerClient` targeting normalized `base_url`.
    pub fn new(base_url: String) -> Result<Self, ApiClientError> {
        let http = Client::builder()
            .gzip(true)
            .timeout(Duration::from_secs(60))
            .build()?;
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http,
        })
    }

    /// Fetches `GET /api/v1/audits/{audit_id}/context`.
    pub async fn get_audit_context(
        &self,
        audit_id: &str,
    ) -> Result<AuditContextResponse, ApiClientError> {
        let url = format!(
            "{}/api/v1/audits/{}/context",
            self.base_url,
            encode_path_segment(audit_id)
        );
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Fetches `GET /api/v1/audits/{audit_id}`.
    pub async fn get_audit(
        &self,
        audit_id: &str,
    ) -> Result<ReviewAuditDetailResponse, ApiClientError> {
        let url = format!(
            "{}/api/v1/audits/{}",
            self.base_url,
            encode_path_segment(audit_id)
        );
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Fetches `GET /api/v1/skills/{name}`.
    pub async fn get_skill(&self, name: &str) -> Result<ReviewSkillDetail, ApiClientError> {
        let url = format!(
            "{}/api/v1/skills/{}",
            self.base_url,
            encode_path_segment(name)
        );
        let resp = self.http.get(url).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `POST /api/v1/audits/{audit_id}/prompts` with an explicit timeout.
    pub async fn record_audit_prompt(
        &self,
        audit_id: &str,
        node_key: &str,
        phase: ReviewAuditPromptPhase,
        prompt_md: &str,
        injected_context: &[InjectedContextItem],
        timeout: Duration,
    ) -> Result<(), ApiClientError> {
        let url = format!(
            "{}/api/v1/audits/{}/prompts",
            self.base_url,
            encode_path_segment(audit_id)
        );
        let resp = self
            .http
            .post(url)
            .timeout(timeout)
            .json(&RecordAuditPromptBody {
                node_key,
                phase,
                prompt_md,
                injected_context,
            })
            .send()
            .await?;
        ensure_success(resp).await?;
        Ok(())
    }

    /// Sends `PATCH /api/v1/audits/{audit_id}/runs/{node_key}` with an explicit timeout.
    pub async fn update_audit_run(
        &self,
        audit_id: &str,
        node_key: &str,
        req: &UpdateAuditRunStatusRequest,
        timeout: Duration,
    ) -> Result<ReviewAuditRun, ApiClientError> {
        let url = format!(
            "{}/api/v1/audits/{}/runs/{}",
            self.base_url,
            encode_path_segment(audit_id),
            encode_path_segment(node_key)
        );
        let resp = self
            .http
            .patch(url)
            .timeout(timeout)
            .json(req)
            .send()
            .await?;
        decode_bounded_json(resp).await
    }

    /// Sends `POST /api/v1/audits/{audit_id}/runs/{node_key}/complete`.
    pub async fn complete_audit_run(
        &self,
        audit_id: &str,
        node_key: &str,
        req: &CompleteAuditRunRequest,
    ) -> Result<ReviewAuditDetailResponse, ApiClientError> {
        let url = format!(
            "{}/api/v1/audits/{}/runs/{}/complete",
            self.base_url,
            encode_path_segment(audit_id),
            encode_path_segment(node_key)
        );
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `POST /api/v1/audits/{audit_id}/runs/{node_key}/fail` with an explicit timeout.
    pub async fn fail_audit_run(
        &self,
        audit_id: &str,
        node_key: &str,
        req: &FailAuditRunRequest,
        timeout: Duration,
    ) -> Result<ReviewAuditDetailResponse, ApiClientError> {
        let url = format!(
            "{}/api/v1/audits/{}/runs/{}/fail",
            self.base_url,
            encode_path_segment(audit_id),
            encode_path_segment(node_key)
        );
        let resp = self
            .http
            .post(url)
            .timeout(timeout)
            .json(req)
            .send()
            .await?;
        decode_bounded_json(resp).await
    }
}

impl SkillFetcher for ServerClient {
    fn get_skill<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, Result<ReviewSkillDetail, SkillCacheError>> {
        Box::pin(async move {
            self.get_skill(name).await.map_err(|err| {
                if err.is_not_found() {
                    SkillCacheError::Changed(format!("review skill {name:?} not found"))
                } else {
                    SkillCacheError::Fetch(format!("fetch review skill {name:?}: {err}"))
                }
            })
        })
    }
}

async fn read_bounded_bytes(mut resp: Response) -> Result<(StatusCode, Vec<u8>), ApiClientError> {
    let status = resp.status();
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if body.len().saturating_add(chunk.len()) > MAX_HTTP_BODY_BYTES {
            return Err(ApiClientError::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok((status, body))
}

async fn ensure_success(resp: Response) -> Result<Vec<u8>, ApiClientError> {
    let (status, body) = read_bounded_bytes(resp).await?;
    if status.is_success() {
        return Ok(body);
    }
    if let Ok(env) = serde_json::from_slice::<ErrorEnvelope>(&body) {
        return Err(ApiClientError::Http {
            status: status.as_u16(),
            code: Some(env.error.code),
            message: env.error.message,
        });
    }
    let fallback = String::from_utf8_lossy(&body).trim().to_string();
    let message = if fallback.is_empty() {
        status
            .canonical_reason()
            .unwrap_or("request failed")
            .to_string()
    } else {
        fallback
    };
    Err(ApiClientError::Http {
        status: status.as_u16(),
        code: None,
        message,
    })
}

async fn decode_bounded_json<T: DeserializeOwned>(resp: Response) -> Result<T, ApiClientError> {
    let body = ensure_success(resp).await?;
    Ok(serde_json::from_slice(&body)?)
}
