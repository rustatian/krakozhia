//! Audit start, cancel, and fix-plan HTTP endpoints.

use krakozhia_protocol::audit::{
    ReviewAuditDetailResponse, StartAuditRequest, SubmitFixPlanRequest,
};
use krakozhia_protocol::url::encode_path_segment;
use serde::Serialize;

use crate::error::ClientError;
use crate::http::{KrakozhiaClient, decode_bounded_json};

/// Parameters for `POST /api/v1/reviews/{id}/fix-plan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitFixPlanParams {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Explicitly approved finding identifiers.
    pub approved_finding_ids: Vec<i64>,
    /// Use findings previously queued in the UI.
    pub use_queued: bool,
}

#[derive(Serialize)]
struct CancelAuditBody<'a> {
    reason: &'a str,
}

impl KrakozhiaClient {
    /// Sends `POST /api/v1/reviews/{id}/audits`.
    pub async fn start_review_audit(
        &self,
        review_id: &str,
        req: &StartAuditRequest,
    ) -> Result<ReviewAuditDetailResponse, ClientError> {
        let url = format!(
            "{}/api/v1/reviews/{}/audits",
            self.base_url,
            encode_path_segment(review_id)
        );
        let resp = self.http.post(url).json(req).send().await?;
        decode_bounded_json(resp).await
    }

    /// Sends `POST /api/v1/reviews/{review_id}/audits/{audit_id}/cancel`.
    pub async fn cancel_review_audit(
        &self,
        review_id: &str,
        audit_id: &str,
        reason: &str,
    ) -> Result<ReviewAuditDetailResponse, ClientError> {
        let url = format!(
            "{}/api/v1/reviews/{}/audits/{}/cancel",
            self.base_url,
            encode_path_segment(review_id),
            encode_path_segment(audit_id)
        );
        let resp = self
            .http
            .post(url)
            .json(&CancelAuditBody { reason })
            .send()
            .await?;
        decode_bounded_json(resp).await
    }

    /// Sends `POST /api/v1/reviews/{id}/fix-plan`.
    pub async fn submit_review_fix_plan(
        &self,
        params: &SubmitFixPlanParams,
    ) -> Result<ReviewAuditDetailResponse, ClientError> {
        let url = format!(
            "{}/api/v1/reviews/{}/fix-plan",
            self.base_url,
            encode_path_segment(&params.review_id)
        );
        let body = SubmitFixPlanRequest {
            audit_id: params.audit_id.clone(),
            approved_finding_ids: params.approved_finding_ids.clone(),
            use_queued: params.use_queued,
        };
        let resp = self.http.post(url).json(&body).send().await?;
        decode_bounded_json(resp).await
    }
}
