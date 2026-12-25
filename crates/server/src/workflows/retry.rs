//! Deterministic `RetryAuditNodeWorkflow` preserving existing audit graph topology.

use std::collections::BTreeMap;

use krakozhia_protocol::audit::{ReviewAuditMode, ReviewerScope};
use krakozhia_protocol::temporal::NodeSpec;
use serde::{Deserialize, Serialize};
use temporalio_macros::{workflow, workflow_methods};
use temporalio_sdk::{WorkflowContext, WorkflowResult};

use super::activities::PrepareAuditInput;
use super::audit::{
    AuditCoords, AuditOpError, AuditOps, ReviewAuditWorkflowOutput, TemporalAuditOps,
    execute_and_commit_reviewer, finalize_graph, op_err_to_termination, record_outcome,
    run_anchor_and_optional_synthesis,
};

/// Input payload for `RetryAuditNodeWorkflow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryAuditNodeWorkflowInput {
    /// Audit identifier.
    pub audit_id: String,
    /// Review identifier.
    pub review_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Full or delta audit mode.
    pub mode: ReviewAuditMode,
    /// Base revision number for delta audits.
    #[serde(default)]
    pub base_revision: i32,
    /// Persisted reviewer scope governing synthesis eligibility.
    #[serde(default)]
    pub reviewer_scope: ReviewerScope,
    /// Node specification to execute (`None` retries `synthesizer` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_spec: Option<NodeSpec>,
    /// Optional prior CLI session ID to resume.
    #[serde(default)]
    pub prior_session_id: String,
}

/// Executes one retry pass without overwriting existing graph nodes or edges.
pub async fn run_retry_audit_node<O: AuditOps>(
    ops: &O,
    input: &RetryAuditNodeWorkflowInput,
) -> Result<ReviewAuditWorkflowOutput, AuditOpError> {
    let coords = AuditCoords {
        audit_id: &input.audit_id,
        review_id: &input.review_id,
        revision: input.revision,
        mode: input.mode,
        base_revision: input.base_revision,
    };
    let mut node_sessions = BTreeMap::new();
    let mut failed_nodes = BTreeMap::new();

    let prep = ops
        .prepare_audit_artifacts(PrepareAuditInput {
            review_id: coords.review_id.to_string(),
            audit_id: coords.audit_id.to_string(),
            revision: coords.revision,
            mode: coords.mode,
            base_revision: coords.base_revision,
            reviewer_scope: input.reviewer_scope,
            apply_gate_patch: false,
        })
        .await?;

    if let Some(spec) = input.node_spec.clone() {
        let outcome = execute_and_commit_reviewer(
            ops,
            &coords,
            &prep.manifest_key,
            spec,
            input.prior_session_id.clone(),
        )
        .await?;
        record_outcome(outcome, &mut node_sessions, &mut failed_nodes);
    }

    run_anchor_and_optional_synthesis(
        ops,
        &coords,
        &prep.manifest_key,
        input.reviewer_scope,
        &mut node_sessions,
    )
    .await?;

    finalize_graph(ops, &coords, &mut node_sessions, failed_nodes).await
}

/// Bounded Temporal workflow retrying one failed audit node.
#[workflow]
#[derive(Default)]
pub struct RetryAuditNodeWorkflow;

#[workflow_methods]
impl RetryAuditNodeWorkflow {
    /// Retries one reviewer, specialist, or synthesizer node and re-finalizes.
    #[run]
    pub async fn run(
        ctx: &mut WorkflowContext<Self>,
        input: RetryAuditNodeWorkflowInput,
    ) -> WorkflowResult<ReviewAuditWorkflowOutput> {
        let ops = TemporalAuditOps::new(ctx);
        run_retry_audit_node(&ops, &input)
            .await
            .map_err(op_err_to_termination)
    }
}
