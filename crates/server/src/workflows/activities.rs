//! Server-side Temporal activities and remote worker activity contracts.

use std::collections::BTreeMap;
use std::sync::Arc;

use krakozhia_protocol::audit::{ReviewAuditMode, ReviewAuditStatus, ReviewerScope};
use krakozhia_protocol::temporal::{
    ACTIVITY_RUN_PLANNER, ACTIVITY_RUN_REVIEWER, ACTIVITY_RUN_SYNTHESIZER, ERR_TYPE_INVALID_INPUT,
    NodeSpec, PlannerActivityInput, ReviewerActivityInput, SynthesizerActivityInput,
    WorkerActivityOutcome,
};
use krakozhia_store::StoreError;
use serde::{Deserialize, Serialize};
use temporalio_macros::{activities, activity_definitions};
use temporalio_sdk::ApplicationFailure;
use temporalio_sdk::activities::{ActivityContext, ActivityError};

use super::service::ReviewGraphService;

/// Input payload for `prepare_audit_artifacts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepareAuditInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta audit mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default)]
    pub base_revision: i32,
    /// Enabled reviewer scope persisted on the audit row.
    pub reviewer_scope: ReviewerScope,
    /// True on initial audit runs; false on node retries so graph edges are preserved.
    pub apply_gate_patch: bool,
}

/// Output payload returned by `prepare_audit_artifacts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepareAuditOutput {
    /// RustFS key for `AuditManifest`.
    pub manifest_key: String,
    /// RustFS key for `AuditGateResult`.
    pub gate_key: String,
    /// True when Stage 0 selected the tiny-diff fast path.
    pub tiny_diff: bool,
}

/// Input payload for `apply_audit_plan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyAuditPlanInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Enabled reviewer scope.
    pub reviewer_scope: ReviewerScope,
    /// RustFS key for `AuditGateResult`.
    pub gate_key: String,
    /// Outcome returned by `run_planner`.
    pub planner_outcome: WorkerActivityOutcome,
}

/// Input payload for `commit_node_result`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitNodeResultInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Graph node key.
    pub node_key: String,
    /// Reviewer queue slug.
    pub reviewer: String,
    /// RustFS key for `ReviewerAuditPayload`.
    pub output_key: String,
    /// RustFS key for `PromptArchive`.
    #[serde(default)]
    pub prompt_key: String,
    /// Latest CLI session identifier.
    #[serde(default)]
    pub session_id: String,
}

/// Input payload for `record_node_failure`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordNodeFailureInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Graph node key.
    pub node_key: String,
    /// Reviewer queue slug.
    pub reviewer: String,
    /// Redacted failure message.
    pub error: String,
    /// Optional CLI session ID captured before failure.
    #[serde(default)]
    pub session_id: String,
    /// Optional RustFS prompt archive key uploaded before failure.
    #[serde(default)]
    pub prompt_key: String,
}

/// Input payload for `validate_anchors_and_stage_synthesis`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSynthesisInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Audited revision number.
    pub revision: i32,
}

/// Output payload returned by `validate_anchors_and_stage_synthesis`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSynthesisOutput {
    /// Total raw findings recorded on the audit.
    pub raw_finding_count: usize,
    /// RustFS key for `raw_findings.json` when findings exist.
    #[serde(default)]
    pub raw_findings_key: String,
}

/// Input payload for `apply_audit_synthesis`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyAuditSynthesisInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Outcome returned by `run_synthesizer`.
    pub synth_outcome: WorkerActivityOutcome,
}

/// Input payload for `skip_audit_synthesizer`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkipSynthesizerInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Short skip rationale.
    pub reason: String,
}

/// Input payload for `finalize_audit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalizeAuditInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Failed reviewer runs observed by the workflow.
    #[serde(default)]
    pub failed_reviewers: Vec<krakozhia_protocol::audit::FailedReviewerRun>,
}

/// Output payload returned by `finalize_audit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalizeAuditOutput {
    /// Resulting audit status.
    pub status: ReviewAuditStatus,
    /// Completed reviewer session IDs keyed by node key.
    #[serde(default)]
    pub completed_node_sessions: BTreeMap<String, String>,
}

/// Activities hosted by the server workflow worker on `WORKFLOW_QUEUE`.
pub struct ServerActivities {
    graph_service: Arc<ReviewGraphService>,
}

impl ServerActivities {
    /// Creates a server activity handler wrapping `graph_service`.
    pub fn new(graph_service: Arc<ReviewGraphService>) -> Self {
        Self { graph_service }
    }
}

fn map_service_error(err: StoreError) -> ActivityError {
    match err {
        StoreError::InvalidArgument(msg) => ActivityError::application(
            ApplicationFailure::builder(std::io::Error::new(std::io::ErrorKind::InvalidInput, msg))
                .type_name(ERR_TYPE_INVALID_INPUT.to_string())
                .non_retryable(true)
                .build(),
        ),
        other => ActivityError::from(other),
    }
}

#[activities]
impl ServerActivities {
    /// Stages immutable revision snapshot, gate JSON, and manifest JSON in RustFS.
    #[activity(name = "prepare_audit_artifacts")]
    pub async fn prepare_audit_artifacts(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: PrepareAuditInput,
    ) -> Result<PrepareAuditOutput, ActivityError> {
        self.graph_service
            .prepare_audit_artifacts(input)
            .await
            .map_err(map_service_error)
    }

    /// Validates planner output or builds fallback plan and patches the audit graph atomically.
    #[activity(name = "apply_audit_plan")]
    pub async fn apply_audit_plan(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: ApplyAuditPlanInput,
    ) -> Result<Vec<NodeSpec>, ActivityError> {
        self.graph_service
            .apply_audit_plan(input)
            .await
            .map_err(map_service_error)
    }

    /// Persists reviewer findings, run state, and prompt archive key from RustFS.
    #[activity(name = "commit_node_result")]
    pub async fn commit_node_result(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: CommitNodeResultInput,
    ) -> Result<(), ActivityError> {
        self.graph_service
            .commit_node_result(input)
            .await
            .map_err(map_service_error)
    }

    /// Records a terminal node failure while preserving session and prompt archive key.
    #[activity(name = "record_node_failure")]
    pub async fn record_node_failure(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: RecordNodeFailureInput,
    ) -> Result<(), ActivityError> {
        self.graph_service
            .record_node_failure(input)
            .await
            .map_err(map_service_error)
    }

    /// Verifies unverified anchors and uploads `raw_findings.json` for synthesis.
    #[activity(name = "validate_anchors_and_stage_synthesis")]
    pub async fn validate_anchors_and_stage_synthesis(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: StageSynthesisInput,
    ) -> Result<StageSynthesisOutput, ActivityError> {
        self.graph_service
            .validate_anchors_and_stage_synthesis(input)
            .await
            .map_err(map_service_error)
    }

    /// Applies sanitized Stage 2 duplicate clusters and auto-dismissals from RustFS.
    #[activity(name = "apply_audit_synthesis")]
    pub async fn apply_audit_synthesis(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: ApplyAuditSynthesisInput,
    ) -> Result<(), ActivityError> {
        self.graph_service
            .apply_audit_synthesis(input)
            .await
            .map_err(map_service_error)
    }

    /// Marks the synthesizer node skipped idempotently.
    #[activity(name = "skip_audit_synthesizer")]
    pub async fn skip_audit_synthesizer(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: SkipSynthesizerInput,
    ) -> Result<(), ActivityError> {
        self.graph_service
            .skip_audit_synthesizer(input)
            .await
            .map_err(map_service_error)
    }

    /// Reconciles failed reviewers and finalizes audit status idempotently.
    #[activity(name = "finalize_audit")]
    pub async fn finalize_audit(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: FinalizeAuditInput,
    ) -> Result<FinalizeAuditOutput, ActivityError> {
        self.graph_service
            .finalize_audit(input)
            .await
            .map_err(map_service_error)
    }
}

/// Declarations for remote reviewer, planner, and synthesizer activities hosted on worker queues.
pub struct RemoteReviewerActivities;

#[activity_definitions]
impl RemoteReviewerActivities {
    /// Executes one reviewer or specialist node on `AGY_QUEUE` or `CODEX_QUEUE`.
    #[activity(name = ACTIVITY_RUN_REVIEWER)]
    pub fn run_reviewer(
        _input: ReviewerActivityInput,
    ) -> Result<WorkerActivityOutcome, ActivityError> {
        unimplemented!()
    }

    /// Executes the Stage 1 planner on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_RUN_PLANNER)]
    pub fn run_planner(
        _input: PlannerActivityInput,
    ) -> Result<WorkerActivityOutcome, ActivityError> {
        unimplemented!()
    }

    /// Executes the Stage 2 synthesizer on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_RUN_SYNTHESIZER)]
    pub fn run_synthesizer(
        _input: SynthesizerActivityInput,
    ) -> Result<WorkerActivityOutcome, ActivityError> {
        unimplemented!()
    }
}
