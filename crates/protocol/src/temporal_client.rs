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

use crate::error::validate_review_id;
use crate::review::ReviewSummary;
use crate::temporal::{
    CancelAuditInput, DEFAULT_TEMPORAL_NAMESPACE, PushRevisionInput, QUERY_GET_STATE,
    REVIEW_MEMO_KEY, ReviewWorkflowInput, ReviewWorkflowState, SubmitFixPlanInput,
    SubmitTriageInput, UPDATE_CANCEL_AUDIT, UPDATE_PUSH_REVISION, UPDATE_STATUS,
    UPDATE_SUBMIT_FIX_PLAN, UPDATE_SUBMIT_TRIAGE, UpdateReviewStatusInput, WORKFLOW_QUEUE,
    WORKFLOW_REVIEW, review_workflow_id,
};

const MAX_LIST_SCAN_LIMIT: usize = 500;
const GRPC_CODE_NOT_FOUND: i32 = 5;
const GRPC_CODE_FAILED_PRECONDITION: i32 = 9;

/// Visibility execution status scope for `list_reviews`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReviewListScope {
    /// Include only currently running workflows.
    #[default]
    RunningOnly,
    /// Include only normally completed (`approved`/`archived`) workflows.
    CompletedOnly,
    /// Include running and normally completed (`approved`/`archived`) workflows.
    RunningAndCompleted,
}

impl ReviewListScope {
    /// Builds the Temporal Visibility filter query for this scope.
    pub fn visibility_query(self) -> String {
        match self {
            Self::RunningOnly => {
                format!("WorkflowType = '{WORKFLOW_REVIEW}' AND ExecutionStatus = 'Running'")
            }
            Self::CompletedOnly => {
                format!("WorkflowType = '{WORKFLOW_REVIEW}' AND ExecutionStatus = 'Completed'")
            }
            Self::RunningAndCompleted => format!(
                "WorkflowType = '{WORKFLOW_REVIEW}' AND (ExecutionStatus = 'Running' OR ExecutionStatus = 'Completed')"
            ),
        }
    }
}

fn effective_list_scan_limit(limit: usize) -> usize {
    if limit == 0 {
        MAX_LIST_SCAN_LIMIT
    } else {
        limit.min(MAX_LIST_SCAN_LIMIT)
    }
}

/// Errors returned by [`ReviewTemporalClient`] and shared Temporal connection helpers.
#[derive(Debug, Error)]
pub enum TemporalClientError {
    /// Invalid Temporal endpoint URL.
    #[error("invalid temporal url: {0}")]
    InvalidUrl(String),
    /// Invalid caller input (such as an unsafe review ID).
    #[error("invalid temporal input: {0}")]
    InvalidInput(String),
    /// Failed to serialize or deserialize a Temporal payload.
    #[error("temporal payload error: {0}")]
    Payload(String),
    /// Review workflow already exists and conflicts with start policy.
    #[error("review workflow already exists: {0}")]
    AlreadyExists(String),
    /// Requested review workflow was not found.
    #[error("review workflow not found: {0}")]
    NotFound(String),
    /// Target review workflow has already completed or closed.
    #[error("review workflow already completed: {0}")]
    AlreadyCompleted(String),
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
    /// Parsed endpoint URL with explicit `http://` or `https://` scheme.
    pub url: Url,
    /// True when native-root TLS must be enabled.
    pub use_tls: bool,
}

/// Normalizes a Temporal address and reports whether TLS must be enabled.
///
/// Schemeless addresses default to `http://` so cluster-internal services such as
/// `temporal-frontend.temporal.svc.cluster.local:7233` work without TLS while LAN
/// clients use `https://temporal-grpc.lab.rustatian.me`.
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
        .map_err(|err| TemporalClientError::InvalidUrl(err.to_string()))?;
    let use_tls = parsed.scheme() == "https";
    if parsed.scheme() != "http" && !use_tls {
        return Err(TemporalClientError::InvalidUrl(format!(
            "unsupported scheme {:?}",
            parsed.scheme()
        )));
    }
    Ok(NormalizedTemporalEndpoint {
        url: parsed,
        use_tls,
    })
}

/// Connects a raw Temporal SDK [`Client`] using shared endpoint normalization and TLS rules.
pub async fn connect_temporal_client(
    address: &str,
    namespace: &str,
) -> Result<Client, TemporalClientError> {
    let ep = normalize_temporal_endpoint(address)?;
    let ns = if namespace.trim().is_empty() {
        DEFAULT_TEMPORAL_NAMESPACE.to_string()
    } else {
        namespace.trim().to_string()
    };

    let conn_opts = if ep.use_tls {
        ConnectionOptions::new(ep.url)
            .tls_options(TlsOptions::default())
            .build()
    } else {
        ConnectionOptions::new(ep.url).build()
    };
    let connection = Connection::connect(conn_opts)
        .await
        .map_err(|err| TemporalClientError::Rpc(err.to_string()))?;
    Client::new(connection, ClientOptions::new(ns).build())
        .map_err(|err| TemporalClientError::Rpc(err.to_string()))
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
        let client = connect_temporal_client(address, namespace).await?;
        Ok(Self {
            client,
            converter: PayloadConverter::serde_json(),
        })
    }

    /// Starts a new `ReviewWorkflow` on `task_queue` with initial summary memo and returns its workflow ID.
    pub async fn start_review(
        &self,
        task_queue: &str,
        input: &ReviewWorkflowInput,
        initial_memo: &ReviewSummary,
    ) -> Result<String, TemporalClientError> {
        let clean_id = checked_review_id(&input.review_id)?;
        let wf_id = review_workflow_id(&clean_id);
        let queue = if task_queue.trim().is_empty() {
            WORKFLOW_QUEUE.to_string()
        } else {
            task_queue.trim().to_string()
        };
        let raw_input = self.encode_raw(input)?;
        let mut memo = MemoValues::new();
        memo.insert(REVIEW_MEMO_KEY, initial_memo.clone());
        let opts = WorkflowStartOptions::new(queue, wf_id.clone())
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
        let clean_id = checked_review_id(review_id)?;
        let wf_id = review_workflow_id(&clean_id);
        let handle = self
            .client
            .get_workflow_handle::<UntypedWorkflow>(wf_id.clone());
        let raw = handle
            .query(
                UntypedQuery::new(QUERY_GET_STATE),
                unit_query_input(),
                WorkflowQueryOptions::default(),
            )
            .await
            .map_err(|err| map_query_error(&wf_id, err))?;
        self.decode_raw(raw)
    }

    /// Lists review summaries matching `scope` from Temporal Visibility memos sorted by `updated_at` DESC.
    ///
    /// Pass `limit == 0` to scan up to `MAX_LIST_SCAN_LIMIT` rows; positive limits are capped at `MAX_LIST_SCAN_LIMIT`.
    pub async fn list_reviews_with_scope(
        &self,
        limit: usize,
        scope: ReviewListScope,
    ) -> Result<Vec<ReviewSummary>, TemporalClientError> {
        let query = scope.visibility_query();
        let scan_limit = effective_list_scan_limit(limit);
        let opts = WorkflowListOptions::builder().limit(scan_limit).build();
        let mut stream = self.client.list_workflows(query, opts);
        let mut reviews = Vec::new();
        while let Some(item) = stream.next().await {
            let exec = item.map_err(|err| TemporalClientError::Rpc(err.to_string()))?;
            let memo = exec.memo();
            match memo.get::<ReviewSummary>(REVIEW_MEMO_KEY) {
                Ok(Some(summary)) => {
                    if let Err(err) = validate_review_id(&summary.review.id) {
                        tracing::warn!(
                            workflow_id = %exec.id(),
                            review_id = %summary.review.id,
                            error = %err,
                            "skipping review memo with invalid review_id"
                        );
                        continue;
                    }
                    reviews.push(summary);
                }
                Ok(None) => {
                    tracing::warn!(workflow_id = %exec.id(), "review workflow is missing summary memo");
                }
                Err(err) => {
                    tracing::warn!(
                        workflow_id = %exec.id(),
                        error = %err,
                        "failed to decode review workflow summary memo"
                    );
                }
            }
        }
        reviews.sort_by_key(|a| std::cmp::Reverse(a.review.updated_at));
        if limit > 0 {
            reviews.truncate(limit);
        }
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
        let clean_id = checked_review_id(review_id)?;
        let wf_id = review_workflow_id(&clean_id);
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
        let clean_id = checked_review_id(review_id)?;
        let wf_id = review_workflow_id(&clean_id);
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

fn checked_review_id(raw: &str) -> Result<String, TemporalClientError> {
    let trimmed = raw.trim();
    validate_review_id(trimmed).map_err(|err| TemporalClientError::InvalidInput(err.message))?;
    Ok(trimmed.to_string())
}

fn map_query_error(wf_id: &str, err: WorkflowQueryError) -> TemporalClientError {
    match err {
        WorkflowQueryError::NotFound(_) => TemporalClientError::NotFound(wf_id.to_string()),
        WorkflowQueryError::PayloadConversion(e) => TemporalClientError::Payload(e.to_string()),
        other => TemporalClientError::Rpc(other.to_string()),
    }
}

fn map_update_error(wf_id: &str, err: WorkflowUpdateError) -> TemporalClientError {
    match err {
        WorkflowUpdateError::NotFound(_) => TemporalClientError::NotFound(wf_id.to_string()),
        WorkflowUpdateError::Failed(failure) => {
            let msg = failure.message.trim();
            if msg.is_empty() {
                TemporalClientError::Rejected(format!("update rejected: {failure:?}"))
            } else {
                TemporalClientError::Rejected(msg.to_string())
            }
        }
        WorkflowUpdateError::PayloadConversion(e) => TemporalClientError::Payload(e.to_string()),
        WorkflowUpdateError::Rpc(status) => {
            let code = status.code() as i32;
            let msg = status.message().to_ascii_lowercase();
            if code == GRPC_CODE_NOT_FOUND {
                TemporalClientError::NotFound(wf_id.to_string())
            } else if code == GRPC_CODE_FAILED_PRECONDITION
                && msg.contains("workflow execution already completed")
            {
                TemporalClientError::AlreadyCompleted(wf_id.to_string())
            } else {
                TemporalClientError::Rpc(status.to_string())
            }
        }
        other => TemporalClientError::Rpc(other.to_string()),
    }
}

fn map_interaction_error(wf_id: &str, err: WorkflowInteractionError) -> TemporalClientError {
    match err {
        WorkflowInteractionError::NotFound(_) => TemporalClientError::NotFound(wf_id.to_string()),
        WorkflowInteractionError::Rpc(status) => {
            let code = status.code() as i32;
            let msg = status.message().to_ascii_lowercase();
            if code == GRPC_CODE_NOT_FOUND {
                TemporalClientError::NotFound(wf_id.to_string())
            } else if code == GRPC_CODE_FAILED_PRECONDITION
                && msg.contains("workflow execution already completed")
            {
                TemporalClientError::AlreadyCompleted(wf_id.to_string())
            } else {
                TemporalClientError::Rpc(status.to_string())
            }
        }
        other => TemporalClientError::Rpc(other.to_string()),
    }
}

// Zero-argument Temporal queries expect 0 payloads; `RawValue::empty()` packs one unencoded default payload.
fn unit_query_input() -> RawValue {
    RawValue::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_endpoint_enables_tls_only_for_https() {
        let http = normalize_temporal_endpoint("127.0.0.1:7233").unwrap();
        assert_eq!(http.url.as_str(), "http://127.0.0.1:7233/");
        assert!(!http.use_tls);

        let https = normalize_temporal_endpoint("https://temporal-grpc.lab.rustatian.me").unwrap();
        assert_eq!(
            https.url.as_str(),
            "https://temporal-grpc.lab.rustatian.me/"
        );
        assert!(https.use_tls);

        assert!(normalize_temporal_endpoint("").is_err());
        assert!(normalize_temporal_endpoint("ftp://host:7233").is_err());
    }

    #[test]
    fn workflow_id_uses_review_prefix_and_validates_review_ids() {
        assert_eq!(review_workflow_id(" abc-123 "), "review-abc-123");
        assert_eq!(
            ReviewListScope::RunningOnly.visibility_query(),
            "WorkflowType = 'ReviewWorkflow' AND ExecutionStatus = 'Running'"
        );
        assert_eq!(
            ReviewListScope::CompletedOnly.visibility_query(),
            "WorkflowType = 'ReviewWorkflow' AND ExecutionStatus = 'Completed'"
        );
        assert_eq!(
            ReviewListScope::RunningAndCompleted.visibility_query(),
            "WorkflowType = 'ReviewWorkflow' AND (ExecutionStatus = 'Running' OR ExecutionStatus = 'Completed')"
        );
        assert_eq!(effective_list_scan_limit(0), MAX_LIST_SCAN_LIMIT);
        assert_eq!(effective_list_scan_limit(100), 100);
        assert_eq!(effective_list_scan_limit(500), MAX_LIST_SCAN_LIMIT);
        assert_eq!(effective_list_scan_limit(1_000), MAX_LIST_SCAN_LIMIT);
        assert!(checked_review_id("rev-123_abc").is_ok());
        assert!(checked_review_id("/").is_err());
        assert!(checked_review_id("-bad").is_err());
        assert!(checked_review_id("../escape").is_err());
    }

    #[test]
    fn unit_query_input_decodes_as_unit_payloads() {
        let converter = PayloadConverter::default();
        let ctx = SerializationContext::new(&SerializationContextData::None, &converter);
        let input = unit_query_input();
        let decoded = converter.from_payloads::<()>(&ctx, input.payloads);
        assert!(
            decoded.is_ok(),
            "unit query input must decode as (), got: {decoded:?}"
        );
    }
}
