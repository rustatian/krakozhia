//! Deterministic `ReviewAuditWorkflow` orchestration abstracted over `AuditOps`.

use std::collections::BTreeMap;
use std::time::Duration;

use futures::future::join_all;
use krakozhia_protocol::audit::{
    FailedReviewerRun, ReviewAuditMode, ReviewAuditStatus, ReviewerScope,
};
use krakozhia_protocol::temporal::{
    AGY_QUEUE, ERR_TYPE_AUTH_EXPIRED, ERR_TYPE_INVALID_INPUT, NodeSpec, PlannerActivityInput,
    ReviewerActivityInput, SynthesizerActivityInput, WorkerActivityOutcome,
};
use krakozhia_review_graph::{
    ExecutionBranch, MODEL_GEMINI_HELIUM_MEDIUM, MODEL_GEMINI_NEON_HIGH, NODE_KEY_AGY_GENERAL,
    NODE_KEY_CODEX_FULL, NODE_KEY_SYNTHESIZER, agy_general_node_spec, branch_for,
    codex_full_node_spec, node_queue_name, node_queue_reviewer,
};
use serde::{Deserialize, Serialize};
use temporalio_common::RetryPolicy;
use temporalio_macros::{workflow, workflow_methods};
use temporalio_sdk::{
    ActivityExecutionError, ActivityOptions, WorkflowContext, WorkflowResult, WorkflowTermination,
};

use super::activities::{
    ApplyAuditPlanInput, ApplyAuditSynthesisInput, CommitNodeResultInput, FinalizeAuditInput,
    FinalizeAuditOutput, PrepareAuditInput, PrepareAuditOutput, RecordNodeFailureInput,
    RemoteReviewerActivities, ServerActivities, SkipSynthesizerInput, StageSynthesisInput,
    StageSynthesisOutput,
};

const SERVER_ACTIVITY_TIMEOUT: Duration = Duration::from_secs(90);
const REVIEWER_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(60);
const REVIEWER_START_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const PLANNER_SYNTH_START_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Input payload for `ReviewAuditWorkflow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAuditWorkflowInput {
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
    /// Enabled reviewer scope persisted for retries.
    #[serde(default)]
    pub reviewer_scope: ReviewerScope,
    /// Prior CLI sessions keyed deterministically by node key.
    #[serde(default)]
    pub node_sessions: BTreeMap<String, String>,
}

/// Output returned when `ReviewAuditWorkflow` completes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAuditWorkflowOutput {
    /// Audit identifier.
    pub audit_id: String,
    /// Resulting audit lifecycle status.
    pub status: ReviewAuditStatus,
    /// Completed session IDs keyed by node key.
    #[serde(default)]
    pub node_sessions: BTreeMap<String, String>,
    /// Failed node errors keyed by node key.
    #[serde(default)]
    pub failed_nodes: BTreeMap<String, String>,
}

/// Error returned by one `AuditOps` step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditOpError {
    /// Workflow or activity was cancelled.
    Cancelled,
    /// Non-cancellation failure message.
    Failed(String),
}

/// Shared execution context passed across workflow helpers.
pub(crate) struct AuditCoords<'a> {
    pub(crate) audit_id: &'a str,
    pub(crate) review_id: &'a str,
    pub(crate) revision: i32,
    pub(crate) mode: ReviewAuditMode,
    pub(crate) base_revision: i32,
}

/// Outcome of running one reviewer or specialist node and persisting its result.
pub(crate) struct NodeExecutionResult {
    pub(crate) node_key: String,
    pub(crate) reviewer: String,
    pub(crate) session_id: Option<String>,
    pub(crate) error: Option<String>,
}

/// Operations executed by `run_review_audit_graph` and `run_retry_audit_node`.
pub trait AuditOps {
    /// Stages snapshot, gate, and manifest artifacts in RustFS.
    fn prepare_audit_artifacts(
        &self,
        input: PrepareAuditInput,
    ) -> impl std::future::Future<Output = Result<PrepareAuditOutput, AuditOpError>>;
    /// Runs the Stage 1 planner activity on `AGY_QUEUE`.
    fn run_planner(
        &self,
        input: PlannerActivityInput,
    ) -> impl std::future::Future<Output = Result<WorkerActivityOutcome, AuditOpError>>;
    /// Validates and persists the audit plan, returning selected specialist specs.
    fn apply_audit_plan(
        &self,
        input: ApplyAuditPlanInput,
    ) -> impl std::future::Future<Output = Result<Vec<NodeSpec>, AuditOpError>>;
    /// Runs one reviewer or specialist node on `AGY_QUEUE` or `CODEX_QUEUE`.
    fn run_reviewer(
        &self,
        input: ReviewerActivityInput,
    ) -> impl std::future::Future<Output = Result<WorkerActivityOutcome, AuditOpError>>;
    /// Commits one completed reviewer result from RustFS to PostgreSQL.
    fn commit_node_result(
        &self,
        input: CommitNodeResultInput,
    ) -> impl std::future::Future<Output = Result<(), AuditOpError>>;
    /// Records one terminal node failure while preserving session and prompt archive key.
    fn record_node_failure(
        &self,
        input: RecordNodeFailureInput,
    ) -> impl std::future::Future<Output = Result<(), AuditOpError>>;
    /// Verifies unverified anchors and uploads `raw_findings.json`.
    fn validate_anchors_and_stage_synthesis(
        &self,
        input: StageSynthesisInput,
    ) -> impl std::future::Future<Output = Result<StageSynthesisOutput, AuditOpError>>;
    /// Runs the Stage 2 synthesizer activity on `AGY_QUEUE`.
    fn run_synthesizer(
        &self,
        input: SynthesizerActivityInput,
    ) -> impl std::future::Future<Output = Result<WorkerActivityOutcome, AuditOpError>>;
    /// Applies sanitized Stage 2 synthesis results from RustFS.
    fn apply_audit_synthesis(
        &self,
        input: ApplyAuditSynthesisInput,
    ) -> impl std::future::Future<Output = Result<(), AuditOpError>>;
    /// Marks the synthesizer node skipped idempotently.
    fn skip_audit_synthesizer(
        &self,
        input: SkipSynthesizerInput,
    ) -> impl std::future::Future<Output = Result<(), AuditOpError>>;
    /// Reconciles failed reviewers and finalizes audit status.
    fn finalize_audit(
        &self,
        input: FinalizeAuditInput,
    ) -> impl std::future::Future<Output = Result<FinalizeAuditOutput, AuditOpError>>;
}

/// Live Temporal implementation of `AuditOps`.
pub(crate) struct TemporalAuditOps<'a, W> {
    ctx: &'a WorkflowContext<W>,
}

impl<'a, W> TemporalAuditOps<'a, W> {
    pub(crate) fn new(ctx: &'a WorkflowContext<W>) -> Self {
        Self { ctx }
    }

    fn map_err(&self, err: ActivityExecutionError) -> AuditOpError {
        if self.ctx.cancellation_token().is_cancelled() || err.as_cancelled().is_some() {
            AuditOpError::Cancelled
        } else {
            AuditOpError::Failed(err.to_string())
        }
    }
}

fn non_retryable_errors() -> Vec<String> {
    vec![
        ERR_TYPE_AUTH_EXPIRED.to_string(),
        ERR_TYPE_INVALID_INPUT.to_string(),
    ]
}

fn server_activity_options() -> ActivityOptions {
    ActivityOptions::with_start_to_close_timeout(SERVER_ACTIVITY_TIMEOUT)
        .retry_policy(
            RetryPolicy::builder()
                .initial_interval(Duration::from_secs(2))
                .backoff_coefficient(2.0)
                .maximum_interval(Duration::from_secs(30))
                .maximum_attempts(3)
                .non_retryable_error_types(non_retryable_errors())
                .build(),
        )
        .build()
}

fn reviewer_activity_options(queue: &str) -> ActivityOptions {
    ActivityOptions::with_start_to_close_timeout(REVIEWER_START_TO_CLOSE_TIMEOUT)
        .task_queue(queue.to_string())
        .heartbeat_timeout(REVIEWER_HEARTBEAT_TIMEOUT)
        .retry_policy(
            RetryPolicy::builder()
                .initial_interval(Duration::from_secs(10))
                .backoff_coefficient(2.0)
                .maximum_interval(Duration::from_secs(120))
                .maximum_attempts(3)
                .non_retryable_error_types(non_retryable_errors())
                .build(),
        )
        .build()
}

fn planner_or_synth_activity_options() -> ActivityOptions {
    ActivityOptions::with_start_to_close_timeout(PLANNER_SYNTH_START_TO_CLOSE_TIMEOUT)
        .task_queue(AGY_QUEUE.to_string())
        .heartbeat_timeout(REVIEWER_HEARTBEAT_TIMEOUT)
        .retry_policy(
            RetryPolicy::builder()
                .initial_interval(Duration::from_secs(5))
                .backoff_coefficient(2.0)
                .maximum_interval(Duration::from_secs(60))
                .maximum_attempts(2)
                .non_retryable_error_types(non_retryable_errors())
                .build(),
        )
        .build()
}

impl<W> AuditOps for TemporalAuditOps<'_, W> {
    async fn prepare_audit_artifacts(
        &self,
        input: PrepareAuditInput,
    ) -> Result<PrepareAuditOutput, AuditOpError> {
        self.ctx
            .execute_activity(
                ServerActivities::prepare_audit_artifacts,
                input,
                server_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn run_planner(
        &self,
        input: PlannerActivityInput,
    ) -> Result<WorkerActivityOutcome, AuditOpError> {
        self.ctx
            .execute_activity(
                RemoteReviewerActivities::run_planner,
                input,
                planner_or_synth_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn apply_audit_plan(
        &self,
        input: ApplyAuditPlanInput,
    ) -> Result<Vec<NodeSpec>, AuditOpError> {
        self.ctx
            .execute_activity(
                ServerActivities::apply_audit_plan,
                input,
                server_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn run_reviewer(
        &self,
        input: ReviewerActivityInput,
    ) -> Result<WorkerActivityOutcome, AuditOpError> {
        let queue = node_queue_name(&input.spec.node_key, &input.spec.reviewer);
        self.ctx
            .execute_activity(
                RemoteReviewerActivities::run_reviewer,
                input,
                reviewer_activity_options(queue),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn commit_node_result(&self, input: CommitNodeResultInput) -> Result<(), AuditOpError> {
        self.ctx
            .execute_activity(
                ServerActivities::commit_node_result,
                input,
                server_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn record_node_failure(&self, input: RecordNodeFailureInput) -> Result<(), AuditOpError> {
        self.ctx
            .execute_activity(
                ServerActivities::record_node_failure,
                input,
                server_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn validate_anchors_and_stage_synthesis(
        &self,
        input: StageSynthesisInput,
    ) -> Result<StageSynthesisOutput, AuditOpError> {
        self.ctx
            .execute_activity(
                ServerActivities::validate_anchors_and_stage_synthesis,
                input,
                server_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn run_synthesizer(
        &self,
        input: SynthesizerActivityInput,
    ) -> Result<WorkerActivityOutcome, AuditOpError> {
        self.ctx
            .execute_activity(
                RemoteReviewerActivities::run_synthesizer,
                input,
                planner_or_synth_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn apply_audit_synthesis(
        &self,
        input: ApplyAuditSynthesisInput,
    ) -> Result<(), AuditOpError> {
        self.ctx
            .execute_activity(
                ServerActivities::apply_audit_synthesis,
                input,
                server_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn skip_audit_synthesizer(
        &self,
        input: SkipSynthesizerInput,
    ) -> Result<(), AuditOpError> {
        self.ctx
            .execute_activity(
                ServerActivities::skip_audit_synthesizer,
                input,
                server_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn finalize_audit(
        &self,
        input: FinalizeAuditInput,
    ) -> Result<FinalizeAuditOutput, AuditOpError> {
        self.ctx
            .execute_activity(
                ServerActivities::finalize_audit,
                input,
                server_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }
}

/// Converts an `AuditOpError` into a `WorkflowTermination`.
pub(crate) fn op_err_to_termination(err: AuditOpError) -> WorkflowTermination {
    match err {
        AuditOpError::Cancelled => WorkflowTermination::cancelled(),
        AuditOpError::Failed(msg) => WorkflowTermination::from(
            temporalio_sdk::ApplicationFailure::builder(std::io::Error::other(msg)).build(),
        ),
    }
}

/// Executes the full Review Graph workflow using `ops`.
pub async fn run_review_audit_graph<O: AuditOps>(
    ops: &O,
    input: &ReviewAuditWorkflowInput,
) -> Result<ReviewAuditWorkflowOutput, AuditOpError> {
    let coords = AuditCoords {
        audit_id: &input.audit_id,
        review_id: &input.review_id,
        revision: input.revision,
        mode: input.mode,
        base_revision: input.base_revision,
    };
    let mut node_sessions = input.node_sessions.clone();
    let mut failed_nodes = BTreeMap::new();

    let prep = ops
        .prepare_audit_artifacts(PrepareAuditInput {
            review_id: coords.review_id.to_string(),
            audit_id: coords.audit_id.to_string(),
            revision: coords.revision,
            mode: coords.mode,
            base_revision: coords.base_revision,
            reviewer_scope: input.reviewer_scope,
            apply_gate_patch: true,
        })
        .await?;

    match branch_for(input.reviewer_scope, prep.tiny_diff) {
        ExecutionBranch::CodexOnly => {
            let spec = codex_full_node_spec();
            let prior = prior_session_for(&node_sessions, &spec);
            let outcome =
                execute_and_commit_reviewer(ops, &coords, &prep.manifest_key, spec, prior).await?;
            record_outcome(outcome, &mut node_sessions, &mut failed_nodes);
        }
        ExecutionBranch::TinyDiff { include_codex } => {
            let codex_fut = run_optional_codex(
                ops,
                &coords,
                &prep.manifest_key,
                &node_sessions,
                include_codex,
            );
            let agy_spec = agy_general_node_spec();
            let agy_prior = prior_session_for(&node_sessions, &agy_spec);
            let agy_fut =
                execute_and_commit_reviewer(ops, &coords, &prep.manifest_key, agy_spec, agy_prior);
            let (codex_res, agy_res) = futures::join!(codex_fut, agy_fut);
            if let Some(outcome) = codex_res? {
                record_outcome(outcome, &mut node_sessions, &mut failed_nodes);
            }
            record_outcome(agy_res?, &mut node_sessions, &mut failed_nodes);
        }
        ExecutionBranch::SpecialistGraph { include_codex } => {
            let snapshot_sessions = node_sessions.clone();
            let codex_fut = run_optional_codex(
                ops,
                &coords,
                &prep.manifest_key,
                &snapshot_sessions,
                include_codex,
            );
            let agy_fut = async {
                let planner_outcome = match ops
                    .run_planner(PlannerActivityInput {
                        audit_id: coords.audit_id.to_string(),
                        review_id: coords.review_id.to_string(),
                        revision: coords.revision,
                        mode: coords.mode,
                        base_revision: coords.base_revision,
                        manifest_key: prep.manifest_key.clone(),
                        gate_key: prep.gate_key.clone(),
                        model: MODEL_GEMINI_NEON_HIGH.to_string(),
                    })
                    .await
                {
                    Ok(out) => out,
                    Err(AuditOpError::Cancelled) => return Err(AuditOpError::Cancelled),
                    Err(AuditOpError::Failed(error)) => WorkerActivityOutcome::TerminalFailure {
                        error,
                        prompt_key: String::new(),
                        session_id: String::new(),
                    },
                };
                let specs = ops
                    .apply_audit_plan(ApplyAuditPlanInput {
                        review_id: coords.review_id.to_string(),
                        audit_id: coords.audit_id.to_string(),
                        reviewer_scope: input.reviewer_scope,
                        gate_key: prep.gate_key.clone(),
                        planner_outcome,
                    })
                    .await?;
                let futs = specs.into_iter().map(|spec| {
                    let prior = prior_session_for(&snapshot_sessions, &spec);
                    execute_and_commit_reviewer(ops, &coords, &prep.manifest_key, spec, prior)
                });
                let results = join_all(futs).await;
                let mut outcomes = Vec::with_capacity(results.len());
                for res in results {
                    outcomes.push(res?);
                }
                Ok(outcomes)
            };
            let (codex_res, agy_res) = futures::join!(codex_fut, agy_fut);
            if let Some(outcome) = codex_res? {
                record_outcome(outcome, &mut node_sessions, &mut failed_nodes);
            }
            for outcome in agy_res? {
                record_outcome(outcome, &mut node_sessions, &mut failed_nodes);
            }
        }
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

async fn run_optional_codex<O: AuditOps>(
    ops: &O,
    coords: &AuditCoords<'_>,
    manifest_key: &str,
    sessions: &BTreeMap<String, String>,
    include_codex: bool,
) -> Result<Option<NodeExecutionResult>, AuditOpError> {
    if !include_codex {
        return Ok(None);
    }
    let spec = codex_full_node_spec();
    let prior = prior_session_for(sessions, &spec);
    execute_and_commit_reviewer(ops, coords, manifest_key, spec, prior)
        .await
        .map(Some)
}

pub(crate) async fn execute_and_commit_reviewer<O: AuditOps>(
    ops: &O,
    coords: &AuditCoords<'_>,
    manifest_key: &str,
    spec: NodeSpec,
    prior_session_id: String,
) -> Result<NodeExecutionResult, AuditOpError> {
    let node_key = spec.node_key.clone();
    let reviewer = node_queue_reviewer(&node_key, &spec.reviewer).to_string();
    let outcome = match ops
        .run_reviewer(ReviewerActivityInput {
            audit_id: coords.audit_id.to_string(),
            review_id: coords.review_id.to_string(),
            revision: coords.revision,
            mode: coords.mode,
            base_revision: coords.base_revision,
            manifest_key: manifest_key.to_string(),
            spec,
            prior_session_id,
        })
        .await
    {
        Ok(out) => out,
        Err(AuditOpError::Cancelled) => return Err(AuditOpError::Cancelled),
        Err(AuditOpError::Failed(error)) => WorkerActivityOutcome::TerminalFailure {
            error,
            prompt_key: String::new(),
            session_id: String::new(),
        },
    };

    match outcome {
        WorkerActivityOutcome::Succeeded {
            output_key,
            prompt_key,
            session_id,
        } => {
            ops.commit_node_result(CommitNodeResultInput {
                review_id: coords.review_id.to_string(),
                audit_id: coords.audit_id.to_string(),
                revision: coords.revision,
                node_key: node_key.clone(),
                reviewer: reviewer.clone(),
                output_key,
                prompt_key,
                session_id: session_id.clone(),
            })
            .await?;
            Ok(NodeExecutionResult {
                node_key,
                reviewer,
                session_id: (!session_id.is_empty()).then_some(session_id),
                error: None,
            })
        }
        WorkerActivityOutcome::TerminalFailure {
            error,
            prompt_key,
            session_id,
        } => {
            ops.record_node_failure(RecordNodeFailureInput {
                review_id: coords.review_id.to_string(),
                audit_id: coords.audit_id.to_string(),
                node_key: node_key.clone(),
                reviewer: reviewer.clone(),
                error: error.clone(),
                session_id: session_id.clone(),
                prompt_key,
            })
            .await?;
            Ok(NodeExecutionResult {
                node_key,
                reviewer,
                session_id: (!session_id.is_empty()).then_some(session_id),
                error: Some(error),
            })
        }
    }
}

pub(crate) async fn run_anchor_and_optional_synthesis<O: AuditOps>(
    ops: &O,
    coords: &AuditCoords<'_>,
    manifest_key: &str,
    scope: ReviewerScope,
    node_sessions: &mut BTreeMap<String, String>,
) -> Result<(), AuditOpError> {
    let staged = ops
        .validate_anchors_and_stage_synthesis(StageSynthesisInput {
            review_id: coords.review_id.to_string(),
            audit_id: coords.audit_id.to_string(),
            revision: coords.revision,
        })
        .await?;

    if !scope.includes_agy() {
        return Ok(());
    }
    if staged.raw_finding_count == 0 {
        ops.skip_audit_synthesizer(SkipSynthesizerInput {
            review_id: coords.review_id.to_string(),
            audit_id: coords.audit_id.to_string(),
            reason: "no raw findings".to_string(),
        })
        .await?;
        return Ok(());
    }

    let synth_outcome = match ops
        .run_synthesizer(SynthesizerActivityInput {
            audit_id: coords.audit_id.to_string(),
            review_id: coords.review_id.to_string(),
            revision: coords.revision,
            mode: coords.mode,
            base_revision: coords.base_revision,
            manifest_key: manifest_key.to_string(),
            raw_findings_key: staged.raw_findings_key,
            raw_finding_count: staged.raw_finding_count,
            model: MODEL_GEMINI_HELIUM_MEDIUM.to_string(),
        })
        .await
    {
        Ok(out) => out,
        Err(AuditOpError::Cancelled) => return Err(AuditOpError::Cancelled),
        Err(AuditOpError::Failed(error)) => WorkerActivityOutcome::TerminalFailure {
            error,
            prompt_key: String::new(),
            session_id: String::new(),
        },
    };
    if let WorkerActivityOutcome::Succeeded { session_id, .. } = &synth_outcome
        && !session_id.is_empty()
    {
        node_sessions.insert(NODE_KEY_SYNTHESIZER.to_string(), session_id.clone());
    }
    ops.apply_audit_synthesis(ApplyAuditSynthesisInput {
        review_id: coords.review_id.to_string(),
        audit_id: coords.audit_id.to_string(),
        synth_outcome,
    })
    .await
}

pub(crate) async fn finalize_graph<O: AuditOps>(
    ops: &O,
    coords: &AuditCoords<'_>,
    node_sessions: &mut BTreeMap<String, String>,
    failed_nodes: BTreeMap<String, FailedReviewerRun>,
) -> Result<ReviewAuditWorkflowOutput, AuditOpError> {
    let failed_reviewers: Vec<FailedReviewerRun> = failed_nodes.values().cloned().collect();
    let finalized = ops
        .finalize_audit(FinalizeAuditInput {
            review_id: coords.review_id.to_string(),
            audit_id: coords.audit_id.to_string(),
            failed_reviewers,
        })
        .await?;
    for (nk, sid) in finalized.completed_node_sessions {
        node_sessions.entry(nk).or_insert(sid);
    }
    let failed_messages = failed_nodes
        .into_iter()
        .map(|(k, v)| (k, v.error))
        .collect();
    Ok(ReviewAuditWorkflowOutput {
        audit_id: coords.audit_id.to_string(),
        status: finalized.status,
        node_sessions: std::mem::take(node_sessions),
        failed_nodes: failed_messages,
    })
}

pub(crate) fn record_outcome(
    outcome: NodeExecutionResult,
    node_sessions: &mut BTreeMap<String, String>,
    failed_nodes: &mut BTreeMap<String, FailedReviewerRun>,
) {
    if let Some(error) = outcome.error {
        failed_nodes.insert(
            outcome.node_key.clone(),
            FailedReviewerRun {
                reviewer: outcome.reviewer,
                node_key: outcome.node_key,
                error,
            },
        );
    } else {
        failed_nodes.remove(&outcome.node_key);
        if let Some(sid) = outcome.session_id {
            node_sessions.insert(outcome.node_key, sid);
        }
    }
}

fn prior_session_for(sessions: &BTreeMap<String, String>, spec: &NodeSpec) -> String {
    if let Some(sid) = sessions.get(&spec.node_key)
        && !sid.is_empty()
    {
        return sid.clone();
    }
    if (spec.node_key == NODE_KEY_CODEX_FULL || spec.node_key == NODE_KEY_AGY_GENERAL)
        && let Some(sid) = sessions.get(&spec.reviewer)
    {
        return sid.clone();
    }
    String::new()
}

/// Bounded Temporal workflow running one complete full or delta Review Graph audit.
#[workflow]
#[derive(Default)]
pub struct ReviewAuditWorkflow;

#[workflow_methods]
impl ReviewAuditWorkflow {
    /// Runs the Review Graph audit and exits immediately after finalization.
    #[run]
    pub async fn run(
        ctx: &mut WorkflowContext<Self>,
        input: ReviewAuditWorkflowInput,
    ) -> WorkflowResult<ReviewAuditWorkflowOutput> {
        let ops = TemporalAuditOps::new(ctx);
        run_review_audit_graph(&ops, &input)
            .await
            .map_err(op_err_to_termination)
    }
}
