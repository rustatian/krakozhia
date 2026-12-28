//! Shared Temporal gRPC client wrapping `ReviewWorkflow` queries, updates, and listing.

use std::str::FromStr;

use futures::StreamExt as _;
use serde::Serialize;
use serde::de::DeserializeOwned;
use temporalio_client::errors::{WorkflowQueryError, WorkflowStartError, WorkflowUpdateError};
use temporalio_client::tonic::{Code, Status};
use temporalio_client::{
    Client, ClientOptions, Connection, ConnectionOptions, TlsOptions, UntypedQuery, UntypedUpdate,
    UntypedWorkflow, Url, WorkflowExecuteUpdateOptions, WorkflowIdConflictPolicy,
    WorkflowIdReusePolicy, WorkflowListOptions, WorkflowQueryOptions, WorkflowStartOptions,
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
    UPDATE_CANCEL_AUDIT, UPDATE_PUSH_REVISION, UPDATE_STATUS, UPDATE_SUBMIT_FIX_PLAN,
    UpdateReviewStatusInput, WORKFLOW_QUEUE, WORKFLOW_REVIEW,
};

const MAX_LIST_SCAN_LIMIT: usize = 500;

/// Visibility execution status scope for `list_reviews`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReviewListScope {
    /// Include only currently running workflows.
    #[default]
    RunningOnly,
    /// Include only normally completed (`approved`) workflows.
    CompletedOnly,
}

impl ReviewListScope {
    fn visibility_query(self) -> String {
        match self {
            Self::RunningOnly => {
                format!("WorkflowType = '{WORKFLOW_REVIEW}' AND ExecutionStatus = 'Running'")
            }
            Self::CompletedOnly => {
                format!("WorkflowType = '{WORKFLOW_REVIEW}' AND ExecutionStatus = 'Completed'")
            }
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
    #[error("invalid temporal url: {0}")]
    InvalidUrl(String),
    #[error("invalid temporal input: {0}")]
    InvalidInput(String),
    #[error("temporal payload error: {0}")]
    Payload(String),
    #[error("review workflow already exists: {0}")]
    AlreadyExists(String),
    #[error("review workflow not found: {0}")]
    NotFound(String),
    #[error("review workflow already completed: {0}")]
    AlreadyCompleted(String),
    #[error("temporal request rejected: {0}")]
    Rejected(String),
    #[error("temporal rpc error: {0}")]
    Rpc(String),
}

struct NormalizedTemporalEndpoint {
    url: Url,
    use_tls: bool,
}

fn normalize_temporal_endpoint(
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
    let ns = match namespace.trim() {
        "" => DEFAULT_TEMPORAL_NAMESPACE,
        trimmed => trimmed,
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
    /// Connects to Temporal Frontend gRPC and enables native-root TLS for `https://` URLs.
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
        let wf_id = review_workflow_id(&input.review_id)?;
        let queue = match task_queue.trim() {
            "" => WORKFLOW_QUEUE,
            trimmed => trimmed,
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
        let wf_id = review_workflow_id(review_id)?;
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

    /// Appends a new revision and queues a delta audit.
    pub async fn push_revision(
        &self,
        review_id: &str,
        input: &PushRevisionInput,
    ) -> Result<ReviewWorkflowState, TemporalClientError> {
        self.exec_update(review_id, UPDATE_PUSH_REVISION, input)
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

    /// Transitions the review lifecycle status (approve or reopen).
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
        let wf_id = review_workflow_id(review_id)?;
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

fn review_workflow_id(raw: &str) -> Result<String, TemporalClientError> {
    let trimmed = raw.trim();
    validate_review_id(trimmed).map_err(|err| TemporalClientError::InvalidInput(err.message))?;
    Ok(format!("review-{trimmed}"))
}

fn map_query_error(wf_id: &str, err: WorkflowQueryError) -> TemporalClientError {
    match err {
        WorkflowQueryError::NotFound(_) => TemporalClientError::NotFound(wf_id.to_string()),
        WorkflowQueryError::Rejected { status } => TemporalClientError::Rejected(format!(
            "query rejected for {wf_id}: workflow status {status:?}"
        )),
        WorkflowQueryError::PayloadConversion(e) => TemporalClientError::Payload(e.to_string()),
        WorkflowQueryError::Rpc(status) => map_grpc_status(wf_id, &status),
        other => TemporalClientError::Rejected(other.to_string()),
    }
}

fn map_grpc_status(wf_id: &str, status: &Status) -> TemporalClientError {
    match status.code() {
        Code::NotFound => TemporalClientError::NotFound(wf_id.to_string()),
        Code::FailedPrecondition
            if status
                .message()
                .to_ascii_lowercase()
                .contains("workflow execution already completed") =>
        {
            TemporalClientError::AlreadyCompleted(wf_id.to_string())
        }
        Code::InvalidArgument
        | Code::AlreadyExists
        | Code::PermissionDenied
        | Code::OutOfRange
        | Code::Unimplemented
        | Code::DataLoss
        | Code::Unauthenticated => TemporalClientError::Rejected(status.to_string()),
        _ => TemporalClientError::Rpc(status.to_string()),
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
        WorkflowUpdateError::Rpc(status) => map_grpc_status(wf_id, &status),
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
        assert_eq!(review_workflow_id(" abc-123 ").unwrap(), "review-abc-123");
        assert_eq!(
            ReviewListScope::RunningOnly.visibility_query(),
            "WorkflowType = 'ReviewWorkflow' AND ExecutionStatus = 'Running'"
        );
        assert_eq!(
            ReviewListScope::CompletedOnly.visibility_query(),
            "WorkflowType = 'ReviewWorkflow' AND ExecutionStatus = 'Completed'"
        );
        assert_eq!(effective_list_scan_limit(0), MAX_LIST_SCAN_LIMIT);
        assert_eq!(effective_list_scan_limit(100), 100);
        assert_eq!(effective_list_scan_limit(500), MAX_LIST_SCAN_LIMIT);
        assert_eq!(effective_list_scan_limit(1_000), MAX_LIST_SCAN_LIMIT);
        assert!(review_workflow_id("rev-123_abc").is_ok());
        assert!(review_workflow_id("/").is_err());
        assert!(review_workflow_id("-bad").is_err());
        assert!(review_workflow_id("../escape").is_err());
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

    #[test]
    fn map_query_error_classifies_permanent_and_transient_errors() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum ExpectedKind {
            NotFound,
            AlreadyCompleted,
            Rejected,
            Rpc,
        }

        let cases = [
            (
                "not found variant",
                WorkflowQueryError::NotFound(Status::not_found("missing")),
                ExpectedKind::NotFound,
            ),
            (
                "rejected variant",
                WorkflowQueryError::Rejected { status: None },
                ExpectedKind::Rejected,
            ),
            (
                "completed precondition",
                WorkflowQueryError::Rpc(Status::new(
                    Code::FailedPrecondition,
                    "Workflow execution already completed",
                )),
                ExpectedKind::AlreadyCompleted,
            ),
            (
                "failed precondition",
                WorkflowQueryError::Rpc(Status::new(
                    Code::FailedPrecondition,
                    "no poller seen for task queue recently",
                )),
                ExpectedKind::Rpc,
            ),
            (
                "invalid argument",
                WorkflowQueryError::Rpc(Status::new(Code::InvalidArgument, "bad arg")),
                ExpectedKind::Rejected,
            ),
            (
                "permission denied",
                WorkflowQueryError::Rpc(Status::new(Code::PermissionDenied, "denied")),
                ExpectedKind::Rejected,
            ),
            (
                "unauthenticated",
                WorkflowQueryError::Rpc(Status::new(Code::Unauthenticated, "no auth")),
                ExpectedKind::Rejected,
            ),
            (
                "unimplemented",
                WorkflowQueryError::Rpc(Status::new(Code::Unimplemented, "missing rpc")),
                ExpectedKind::Rejected,
            ),
            (
                "unavailable",
                WorkflowQueryError::Rpc(Status::new(Code::Unavailable, "reset")),
                ExpectedKind::Rpc,
            ),
            (
                "deadline exceeded",
                WorkflowQueryError::Rpc(Status::new(Code::DeadlineExceeded, "timeout")),
                ExpectedKind::Rpc,
            ),
            (
                "resource exhausted",
                WorkflowQueryError::Rpc(Status::new(Code::ResourceExhausted, "throttled")),
                ExpectedKind::Rpc,
            ),
            (
                "internal",
                WorkflowQueryError::Rpc(Status::new(Code::Internal, "transient internal")),
                ExpectedKind::Rpc,
            ),
            (
                "other",
                WorkflowQueryError::Other("unexpected".into()),
                ExpectedKind::Rejected,
            ),
        ];

        for (name, err, expected) in cases {
            let mapped = map_query_error("review-rev-1", err);
            let actual = match mapped {
                TemporalClientError::NotFound(_) => ExpectedKind::NotFound,
                TemporalClientError::AlreadyCompleted(_) => ExpectedKind::AlreadyCompleted,
                TemporalClientError::Rejected(_) => ExpectedKind::Rejected,
                TemporalClientError::Rpc(_) => ExpectedKind::Rpc,
                other => panic!("{name}: unexpected mapped error {other:?}"),
            };
            assert_eq!(actual, expected, "{name}");
        }
    }
}
