//! Server-side Temporal activities and remote reviewer activity definitions.

use std::collections::BTreeMap;
use std::sync::Arc;

use krakozhia_api::types::{
    ACTIVITY_RUN_PLANNER, ACTIVITY_RUN_REVIEWER, ACTIVITY_RUN_SYNTHESIZER, AuditPlan,
    FailedReviewerRun, PlannerActivityInput, PlannerActivityOutput, ReviewAuditMode,
    ReviewAuditStatus, ReviewerActivityInput, ReviewerActivityOutput, SynthesizerActivityInput,
    SynthesizerActivityOutput, SynthesizerOutput,
};
use serde::{Deserialize, Serialize};
use temporalio_macros::{activities, activity_definitions};
use temporalio_sdk::ApplicationFailure;
use temporalio_sdk::activities::{ActivityContext, ActivityError};

use super::graph::AuditGateResult;
use super::service::ReviewGraphService;
use crate::store::StoreError;

/// Non-retryable error type for expired reviewer credentials.
pub const ERR_TYPE_AUTH_EXPIRED: &str = "AuthExpired";
/// Non-retryable error type for invalid activity inputs.
pub const ERR_TYPE_INVALID_INPUT: &str = "InvalidInput";

/// Input payload for `plan_audit_gate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanAuditGateInput {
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
}

/// Input payload for `apply_audit_plan`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyAuditPlanInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Stage 0 gate result.
    pub gate: AuditGateResult,
    /// Validated or deterministic fallback plan.
    pub plan: AuditPlan,
    /// Planner CLI session ID, if any.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub planner_session_id: String,
    /// Planner error message when fallback was used.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub planner_error: String,
}

/// Input payload for `validate_anchors`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidateAnchorsInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Audited revision number.
    pub revision: i32,
}

/// Summary returned by `validate_anchors`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorValidationResult {
    /// Total findings inspected.
    pub total_findings: i32,
    /// Findings with verified anchors.
    pub verified_count: i32,
    /// Findings with unverified anchors.
    pub unverified_count: i32,
}

/// Input payload for `apply_audit_synthesis`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyAuditSynthesisInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Raw or degraded synthesizer output.
    pub output: SynthesizerOutput,
}

/// Input payload for `skip_audit_synthesizer`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkipSynthesizerInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Short skip rationale.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// Input payload for `finalize_audit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalizeAuditInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Reviewer nodes that failed during the workflow run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_reviewers: Vec<FailedReviewerRun>,
}

/// Output payload returned by `finalize_audit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalizeAuditOutput {
    /// Resulting audit lifecycle status.
    pub status: ReviewAuditStatus,
    /// Completed reviewer or specialist session IDs keyed by node key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub completed_node_sessions: BTreeMap<String, String>,
}

/// Activities hosted by the server workflow worker on `WORKFLOW_QUEUE`.
pub struct ServerActivities {
    graph_service: Arc<ReviewGraphService>,
}

impl ServerActivities {
    /// Creates a new server activity handler wrapping `graph_service`.
    pub fn new(graph_service: Arc<ReviewGraphService>) -> Self {
        Self { graph_service }
    }
}

fn map_store_error(err: StoreError) -> ActivityError {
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
    /// Runs Stage 0 deterministic diff gating.
    #[activity(name = "plan_audit_gate")]
    pub async fn plan_audit_gate(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: PlanAuditGateInput,
    ) -> Result<AuditGateResult, ActivityError> {
        self.graph_service
            .plan_audit_gate(input)
            .await
            .map_err(map_store_error)
    }

    /// Persists the validated or fallback plan and specialist node rows.
    #[activity(name = "apply_audit_plan")]
    pub async fn apply_audit_plan(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: ApplyAuditPlanInput,
    ) -> Result<(), ActivityError> {
        self.graph_service
            .apply_audit_plan(input)
            .await
            .map_err(map_store_error)
    }

    /// Runs deterministic anchor verification over raw findings.
    #[activity(name = "validate_anchors")]
    pub async fn validate_anchors(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: ValidateAnchorsInput,
    ) -> Result<AnchorValidationResult, ActivityError> {
        self.graph_service
            .validate_audit_anchors(input)
            .await
            .map_err(map_store_error)
    }

    /// Persists duplicate clusters and auto-dismissals from Stage 2 synthesis.
    #[activity(name = "apply_audit_synthesis")]
    pub async fn apply_audit_synthesis(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: ApplyAuditSynthesisInput,
    ) -> Result<(), ActivityError> {
        self.graph_service
            .apply_audit_synthesis(input)
            .await
            .map_err(map_store_error)
    }

    /// Marks the synthesizer node skipped.
    #[activity(name = "skip_audit_synthesizer")]
    pub async fn skip_audit_synthesizer(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: SkipSynthesizerInput,
    ) -> Result<(), ActivityError> {
        self.graph_service
            .skip_audit_synthesizer(input)
            .await
            .map_err(map_store_error)
    }

    /// Reconciles failed reviewers and transitions the audit status.
    #[activity(name = "finalize_audit")]
    pub async fn finalize_audit(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: FinalizeAuditInput,
    ) -> Result<FinalizeAuditOutput, ActivityError> {
        self.graph_service
            .finalize_audit(input)
            .await
            .map_err(map_store_error)
    }
}

/// Declarations for remote reviewer, planner, and synthesizer activities hosted on worker queues.
pub struct RemoteReviewerActivities;

#[activity_definitions]
impl RemoteReviewerActivities {
    /// Executes one full, general, or specialist reviewer node on `AGY_QUEUE` or `CODEX_QUEUE`.
    #[activity(name = ACTIVITY_RUN_REVIEWER)]
    pub fn run_reviewer(
        _input: ReviewerActivityInput,
    ) -> Result<ReviewerActivityOutput, ActivityError> {
        unimplemented!()
    }

    /// Executes the Stage 1 Planner on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_RUN_PLANNER)]
    pub fn run_planner(
        _input: PlannerActivityInput,
    ) -> Result<PlannerActivityOutput, ActivityError> {
        unimplemented!()
    }

    /// Executes the Stage 2 Synthesizer on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_RUN_SYNTHESIZER)]
    pub fn run_synthesizer(
        _input: SynthesizerActivityInput,
    ) -> Result<SynthesizerActivityOutput, ActivityError> {
        unimplemented!()
    }
}
