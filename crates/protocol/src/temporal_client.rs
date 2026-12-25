//! Shared Temporal gRPC client wrapping `ReviewWorkflow` queries, updates, and listing.

use std::str::FromStr;

use futures::StreamExt as _;
use serde::Serialize;
use serde::de::DeserializeOwned;
use temporalio_client::errors::{
    WorkflowInteractionError, WorkflowQueryError, WorkflowStartError, WorkflowUpdateError,
};
use temporalio_client::{
    Client, ClientOptions, Connection, ConnectionOptions, TlsOptions, UntypedQuery, UntypedUpdate,
    UntypedWorkflow, Url, WorkflowExecuteUpdateOptions, WorkflowIdConflictPolicy,
    WorkflowIdReusePolicy, WorkflowListOptions, WorkflowQueryOptions, WorkflowStartOptions,
    WorkflowTerminateOptions,
};
use temporalio_common::MemoValues;
use temporalio_common::data_converters::{
    GenericPayloadConverter as _, PayloadConverter, RawValue, SerializationContext,
    SerializationContextData,
};
use thiserror::Error;

use crate::review::ReviewSummary;
use crate::temporal::{
    CancelAuditInput, DEFAULT_TEMPORAL_NAMESPACE, PushRevisionInput, QUERY_GET_STATE,
    REVIEW_MEMO_KEY, ReviewWorkflowInput, ReviewWorkflowState, SubmitFixPlanInput,
    SubmitTriageInput, UPDATE_CANCEL_AUDIT, UPDATE_PUSH_REVISION, UPDATE_STATUS,
    UPDATE_SUBMIT_FIX_PLAN, UPDATE_SUBMIT_TRIAGE, UpdateReviewStatusInput, WORKFLOW_QUEUE,
    WORKFLOW_REVIEW, review_workflow_id,
};

/// Errors returned by [`ReviewTemporalClient`].
#[derive(Debug, Error)]
pub enum TemporalClientError {
    /// Invalid Temporal endpoint URL.
    #[error("invalid temporal url: {0}")]
    InvalidUrl(String),
    /// Failed to serialize or deserialize a Temporal payload.
    #[error("temporal payload error: {0}")]
    Payload(String),
    /// Review workflow already exists and conflicts with start policy.
    #[error("review workflow already exists: {0}")]
    AlreadyExists(String),
    /// Requested review workflow was not found.
    #[error("review workflow not found: {0}")]
    NotFound(String),
    /// Update was rejected by a workflow validator.
    #[error("review update rejected: {0}")]
    Rejected(String),
    /// Underlying Temporal RPC or connection failure.
    #[error("temporal rpc error: {0}")]
    Rpc(String),
}

/// Normalized Temporal gRPC endpoint URL and TLS flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedTemporalEndpoint {
    /// Endpoint URL with explicit `http://` or `https://` scheme.
    pub url: String,
    /// True when native-root TLS must be enabled.
    pub use_tls: bool,
}

/// Normalizes a Temporal address and reports whether TLS must be enabled.
pub fn normalize_temporal_endpoint(
    raw: &str,
) -> Result<NormalizedTemporalEndpoint, TemporalClientError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TemporalClientError::InvalidUrl(
            "temporal address is required".to_string(),
        ));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let parsed = Url::from_str(&with_scheme)
        .map_err(|err| TemporalClientError::InvalidUrl(format!("{trimmed}: {err}")))?;
    let use_tls = parsed.scheme() == "https";
    if parsed.scheme() != "http" && !use_tls {
        return Err(TemporalClientError::InvalidUrl(format!(
            "unsupported scheme {:?}",
            parsed.scheme()
        )));
    }
    Ok(NormalizedTemporalEndpoint {
        url: with_scheme,
        use_tls,
    })
}

/// Typed client for `ReviewWorkflow` over Temporal Frontend gRPC.
#[derive(Clone)]
pub struct ReviewTemporalClient {
    client: Client,
    converter: PayloadConverter,
}

impl ReviewTemporalClient {
    /// Connects to Temporal Frontend gRPC, enabling native-root TLS for `https://` URLs.
    pub async fn connect(address: &str, namespace: &str) -> Result<Self, TemporalClientError> {
        let ep = normalize_temporal_endpoint(address)?;
        let url = Url::from_str(&ep.url)
            .map_err(|err| TemporalClientError::InvalidUrl(err.to_string()))?;
        let ns = if namespace.trim().is_empty() {
            DEFAULT_TEMPORAL_NAMESPACE.to_string()
        } else {
            namespace.trim().to_string()
        };

        let conn_opts = if ep.use_tls {
            ConnectionOptions::new(url)
                .tls_options(TlsOptions::default())
                .build()
        } else {
            ConnectionOptions::new(url).build()
        };
        let connection = Connection::connect(conn_opts)
            .await
            .map_err(|err| TemporalClientError::Rpc(err.to_string()))?;
        let client = Client::new(connection, ClientOptions::new(ns).build())
            .map_err(|err| TemporalClientError::Rpc(err.to_string()))?;
        Ok(Self {
            client,
            converter: PayloadConverter::serde_json(),
        })
    }

    /// Starts a new `ReviewWorkflow` with initial summary memo and returns its workflow ID.
    pub async fn start_review(
        &self,
        input: &ReviewWorkflowInput,
        initial_memo: &ReviewSummary,
    ) -> Result<String, TemporalClientError> {
        let wf_id = review_workflow_id(&input.review_id);
        let raw_input = self.encode_raw(input)?;
        let mut memo = MemoValues::new();
        memo.insert(REVIEW_MEMO_KEY, initial_memo.clone());
        let opts = WorkflowStartOptions::new(WORKFLOW_QUEUE, wf_id.clone())
            .id_conflict_policy(WorkflowIdConflictPolicy::Fail)
            .id_reuse_policy(WorkflowIdReusePolicy::AllowDuplicate)
            .memo(memo)
            .build();
        self.client
            .start_workflow(UntypedWorkflow::new(WORKFLOW_REVIEW), raw_input, opts)
            .await
            .map_err(|err| match err {
                WorkflowStartError::AlreadyStarted { .. } => {
                    TemporalClientError::AlreadyExists(wf_id.clone())
                }
                other => TemporalClientError::Rpc(other.to_string()),
            })?;
        Ok(wf_id)
    }

    /// Queries the full state of one review workflow.
    pub async fn get_state(
        &self,
        review_id: &str,
    ) -> Result<ReviewWorkflowState, TemporalClientError> {
        let wf_id = review_workflow_id(review_id);
        let handle = self
            .client
            .get_workflow_handle::<UntypedWorkflow>(wf_id.clone());
        let raw = handle
            .query(
                UntypedQuery::new(QUERY_GET_STATE),
                RawValue::empty(),
                WorkflowQueryOptions::default(),
            )
            .await
            .map_err(|err| map_query_error(&wf_id, err))?;
        self.decode_raw(raw)
    }

    /// Lists review summaries from Temporal Visibility memos in one RPC stream.
    pub async fn list_reviews(
        &self,
        limit: usize,
    ) -> Result<Vec<ReviewSummary>, TemporalClientError> {
        let query = format!("WorkflowType = '{WORKFLOW_REVIEW}'");
        let opts = WorkflowListOptions::builder().limit(limit).build();
        let mut stream = self.client.list_workflows(query, opts);
        let mut reviews = Vec::new();
        while let Some(item) = stream.next().await {
            let exec = item.map_err(|err| TemporalClientError::Rpc(err.to_string()))?;
            let memo = exec.memo();
            if let Ok(Some(summary)) = memo.get::<ReviewSummary>(REVIEW_MEMO_KEY) {
                reviews.push(summary);
            }
        }
        reviews.sort_by_key(|a| std::cmp::Reverse(a.review.updated_at));
        Ok(reviews)
    }

    /// Appends a new revision and queues a delta audit (unless `skip_audit` is true).
    pub async fn push_revision(
        &self,
        review_id: &str,
        input: &PushRevisionInput,
    ) -> Result<ReviewWorkflowState, TemporalClientError> {
        self.exec_update(review_id, UPDATE_PUSH_REVISION, input)
            .await
    }

    /// Submits verified main-agent triage verdicts.
    pub async fn submit_triage(
        &self,
        review_id: &str,
        input: &SubmitTriageInput,
    ) -> Result<ReviewWorkflowState, TemporalClientError> {
        self.exec_update(review_id, UPDATE_SUBMIT_TRIAGE, input)
            .await
    }

    /// Submits human fix-queue decisions.
    pub async fn submit_fix_plan(
        &self,
        review_id: &str,
        input: &SubmitFixPlanInput,
    ) -> Result<ReviewWorkflowState, TemporalClientError> {
        self.exec_update(review_id, UPDATE_SUBMIT_FIX_PLAN, input)
            .await
    }

    /// Transitions the review lifecycle status (approve, archive, reopen, or request changes).
    pub async fn update_status(
        &self,
        review_id: &str,
        input: &UpdateReviewStatusInput,
    ) -> Result<ReviewWorkflowState, TemporalClientError> {
        self.exec_update(review_id, UPDATE_STATUS, input).await
    }

    /// Cancels an active audit inside the review workflow.
    pub async fn cancel_audit(
        &self,
        review_id: &str,
        input: &CancelAuditInput,
    ) -> Result<ReviewWorkflowState, TemporalClientError> {
        self.exec_update(review_id, UPDATE_CANCEL_AUDIT, input)
            .await
    }

    /// Terminates a review workflow permanently.
    pub async fn terminate_review(
        &self,
        review_id: &str,
        reason: &str,
    ) -> Result<(), TemporalClientError> {
        let wf_id = review_workflow_id(review_id);
        let handle = self
            .client
            .get_workflow_handle::<UntypedWorkflow>(wf_id.clone());
        let opts = WorkflowTerminateOptions::builder()
            .reason(reason.to_string())
            .build();
        handle
            .terminate(opts)
            .await
            .map_err(|err| map_interaction_error(&wf_id, err))
    }

    async fn exec_update<T, R>(
        &self,
        review_id: &str,
        update_name: &str,
        input: &T,
    ) -> Result<R, TemporalClientError>
    where
        T: Serialize + Send + Sync + 'static,
        R: DeserializeOwned + 'static,
    {
        let wf_id = review_workflow_id(review_id);
        let raw_input = self.encode_raw(input)?;
        let handle = self
            .client
            .get_workflow_handle::<UntypedWorkflow>(wf_id.clone());
        let raw_out = handle
            .execute_update(
                UntypedUpdate::new(update_name),
                raw_input,
                WorkflowExecuteUpdateOptions::default(),
            )
            .await
            .map_err(|err| map_update_error(&wf_id, err))?;
        self.decode_raw(raw_out)
    }

    fn encode_raw<T: Serialize + 'static>(
        &self,
        value: &T,
    ) -> Result<RawValue, TemporalClientError> {
        let ctx = SerializationContext::new(&SerializationContextData::None, &self.converter);
        let payload = self
            .converter
            .to_payload(&ctx, value)
            .map_err(|err| TemporalClientError::Payload(err.to_string()))?;
        Ok(RawValue::new(vec![payload]))
    }

    fn decode_raw<R: DeserializeOwned + 'static>(
        &self,
        raw: RawValue,
    ) -> Result<R, TemporalClientError> {
        let payload =
            raw.payloads.into_iter().next().ok_or_else(|| {
                TemporalClientError::Payload("empty temporal response".to_string())
            })?;
        let ctx = SerializationContext::new(&SerializationContextData::None, &self.converter);
        self.converter
            .from_payload(&ctx, payload)
            .map_err(|err| TemporalClientError::Payload(err.to_string()))
    }
}

fn map_query_error(wf_id: &str, err: WorkflowQueryError) -> TemporalClientError {
    let text = err.to_string();
    if is_not_found_text(&text) {
        TemporalClientError::NotFound(wf_id.to_string())
    } else {
        TemporalClientError::Rpc(text)
    }
}

fn map_update_error(wf_id: &str, err: WorkflowUpdateError) -> TemporalClientError {
    let text = err.to_string();
    if is_not_found_text(&text) {
        TemporalClientError::NotFound(wf_id.to_string())
    } else if text.to_ascii_lowercase().contains("rejected")
        || text.to_ascii_lowercase().contains("invalid")
    {
        TemporalClientError::Rejected(text)
    } else {
        TemporalClientError::Rpc(text)
    }
}

fn map_interaction_error(wf_id: &str, err: WorkflowInteractionError) -> TemporalClientError {
    let text = err.to_string();
    if is_not_found_text(&text) {
        TemporalClientError::NotFound(wf_id.to_string())
    } else {
        TemporalClientError::Rpc(text)
    }
}

fn is_not_found_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("not found") || lower.contains("notfound")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_endpoint_enables_tls_only_for_https() {
        let http = normalize_temporal_endpoint("127.0.0.1:7233").unwrap();
        assert_eq!(http.url, "http://127.0.0.1:7233");
        assert!(!http.use_tls);

        let https = normalize_temporal_endpoint("https://temporal-grpc.lab.rustatian.me").unwrap();
        assert_eq!(https.url, "https://temporal-grpc.lab.rustatian.me");
        assert!(https.use_tls);

        assert!(normalize_temporal_endpoint("").is_err());
        assert!(normalize_temporal_endpoint("ftp://host:7233").is_err());
    }

    #[test]
    fn workflow_id_uses_review_prefix() {
        assert_eq!(review_workflow_id(" abc-123 "), "review-abc-123");
    }
}
