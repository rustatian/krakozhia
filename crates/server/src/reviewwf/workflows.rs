//! Bounded deterministic Temporal workflows for Review Graph audits and node retries.

use std::collections::BTreeMap;
use std::time::Duration;

use krakozhia_api::types::{
    AGY_QUEUE, AuditPlan, FailedReviewerRun, PlannerActivityInput, ReviewAuditMode,
    ReviewAuditStatus, ReviewSkillSummary, ReviewerActivityInput, SynthesizerActivityInput,
    SynthesizerOutput,
};
use serde::{Deserialize, Serialize};
use temporalio_common::RetryPolicy;
use temporalio_macros::{workflow, workflow_methods};
use temporalio_sdk::workflows::{join, join_all};
use temporalio_sdk::{
    ActivityExecutionError, ActivityOptions, WorkflowContext, WorkflowResult, WorkflowTermination,
};

use super::activities::{
    ApplyAuditPlanInput, ApplyAuditSynthesisInput, ERR_TYPE_AUTH_EXPIRED, ERR_TYPE_INVALID_INPUT,
    FinalizeAuditInput, PlanAuditGateInput, RemoteReviewerActivities, ServerActivities,
    SkipSynthesizerInput, ValidateAnchorsInput,
};
use super::graph::{
    AuditGateResult, EFFORT_HIGH, EFFORT_MEDIUM, MODEL_GEMINI_HELIUM_MEDIUM,
    MODEL_GEMINI_NEON_HIGH, NODE_KEY_AGY_GENERAL, NODE_KEY_CODEX_FULL, NODE_KEY_SYNTHESIZER,
    NodeSpec, REVIEWER_AGY, REVIEWER_CODEX, agy_general_node_spec,
    build_deterministic_fallback_plan, codex_full_node_spec, node_queue_name, node_queue_reviewer,
    specialist_node_spec, validate_audit_plan,
};

const SERVER_ACTIVITY_TIMEOUT: Duration = Duration::from_secs(60);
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
    /// Enabled reviewer slugs (`agy`, `codex`). Empty enables both.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reviewers: Vec<String>,
    /// Prior CLI sessions keyed deterministically by node key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_sessions: BTreeMap<String, String>,
}

/// Result returned when `ReviewAuditWorkflow` exits immediately after finalization.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewAuditWorkflowOutput {
    /// Audit identifier.
    pub audit_id: String,
    /// Resulting audit lifecycle status.
    pub status: ReviewAuditStatus,
    /// Recorded session IDs keyed by node key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub node_sessions: BTreeMap<String, String>,
    /// Failed node errors keyed by node key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub failed_nodes: BTreeMap<String, String>,
}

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
    /// Node specification to retry.
    pub node_spec: NodeSpec,
    /// Optional prior CLI session ID to resume.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prior_session_id: String,
    /// True when Stage 2 synthesis should run if findings exist.
    #[serde(default)]
    pub include_agy: bool,
}

struct IncludedReviewers {
    codex: bool,
    agy: bool,
}

struct NodeRunOutcome {
    node_key: String,
    reviewer: String,
    session_id: Option<String>,
    error: Option<String>,
}

struct AuditRunCoordinates<'a> {
    audit_id: &'a str,
    review_id: &'a str,
    revision: i32,
    mode: ReviewAuditMode,
    base_revision: i32,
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

fn resolve_included_reviewers(reviewers: &[String]) -> IncludedReviewers {
    if reviewers.is_empty() {
        return IncludedReviewers {
            codex: true,
            agy: true,
        };
    }
    let mut codex = false;
    let mut agy = false;
    for item in reviewers {
        match item.trim().to_ascii_lowercase().as_str() {
            REVIEWER_CODEX => codex = true,
            REVIEWER_AGY => agy = true,
            _ => {}
        }
    }
    IncludedReviewers { codex, agy }
}

fn prior_session_for_node(sessions: &BTreeMap<String, String>, spec: &NodeSpec) -> String {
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

fn is_cancelled<W>(ctx: &WorkflowContext<W>, err: &ActivityExecutionError) -> bool {
    ctx.cancellation_token().is_cancelled() || err.as_cancelled().is_some()
}

fn planner_input_from_gate(
    coords: &AuditRunCoordinates<'_>,
    gate: &AuditGateResult,
) -> PlannerActivityInput {
    let candidate_skills = gate
        .candidate_skills
        .iter()
        .map(|sk| ReviewSkillSummary {
            name: sk.name.clone(),
            description: sk.description.clone(),
            languages: sk.languages.clone(),
            path_patterns: sk.path_patterns.clone(),
            lenses: sk.lenses.clone(),
            enabled: true,
            ..Default::default()
        })
        .collect();

    PlannerActivityInput {
        review_id: coords.review_id.to_string(),
        audit_id: coords.audit_id.to_string(),
        revision: coords.revision,
        mode: coords.mode,
        base_revision: coords.base_revision,
        model: MODEL_GEMINI_NEON_HIGH.to_string(),
        reasoning_effort: EFFORT_HIGH.to_string(),
        docs_only: gate.docs_only,
        tiny_diff: gate.tiny_diff,
        non_doc_files: gate.non_doc_files,
        changed_lines: gate.changed_lines,
        bundles: gate.bundles.clone(),
        candidate_skills,
        touched_paths: gate.touched_paths.clone(),
        languages: gate.languages.clone(),
        impact_md_present: gate.impact_md_present,
    }
}

async fn execute_reviewer_node<W>(
    ctx: &WorkflowContext<W>,
    coords: &AuditRunCoordinates<'_>,
    spec: NodeSpec,
    prior_session_id: String,
) -> WorkflowResult<NodeRunOutcome> {
    let queue = node_queue_name(&spec.node_key, &spec.reviewer);
    let reviewer = node_queue_reviewer(&spec.node_key, &spec.reviewer).to_string();
    let res = ctx
        .execute_activity(
            RemoteReviewerActivities::run_reviewer,
            ReviewerActivityInput {
                audit_id: coords.audit_id.to_string(),
                review_id: coords.review_id.to_string(),
                revision: coords.revision,
                mode: coords.mode,
                base_revision: coords.base_revision,
                reviewer: spec.reviewer.clone(),
                node_key: spec.node_key.clone(),
                lens: spec.lens.clone(),
                model: spec.model.clone(),
                reasoning_effort: spec.reasoning_effort.clone(),
                focus_md: spec.focus_md.clone(),
                target_bundles: spec.target_bundles.clone(),
                assigned_skills: spec.assigned_skills.clone(),
                enable_subagents: spec.enable_subagents,
                codex_profile: spec.codex_profile.clone(),
                prior_session_id,
            },
            reviewer_activity_options(queue),
        )
        .await;

    match res {
        Ok(out) => Ok(NodeRunOutcome {
            node_key: spec.node_key,
            reviewer,
            session_id: (!out.session_id.is_empty()).then_some(out.session_id),
            error: None,
        }),
        Err(err) if is_cancelled(ctx, &err) => Err(WorkflowTermination::cancelled()),
        Err(err) => Ok(NodeRunOutcome {
            node_key: spec.node_key,
            reviewer,
            session_id: None,
            error: Some(err.to_string()),
        }),
    }
}

async fn run_anchor_and_synthesis<W>(
    ctx: &WorkflowContext<W>,
    coords: &AuditRunCoordinates<'_>,
    include_agy: bool,
    node_sessions: &mut BTreeMap<String, String>,
) -> WorkflowResult<()> {
    let anchor_res = ctx
        .execute_activity(
            ServerActivities::validate_anchors,
            ValidateAnchorsInput {
                review_id: coords.review_id.to_string(),
                audit_id: coords.audit_id.to_string(),
                revision: coords.revision,
            },
            server_activity_options(),
        )
        .await
        .map_err(|err| {
            if is_cancelled(ctx, &err) {
                WorkflowTermination::cancelled()
            } else {
                WorkflowTermination::from(err)
            }
        })?;

    if anchor_res.total_findings == 0 || !include_agy {
        let reason = if !include_agy {
            "codex-only audit"
        } else {
            "no raw findings"
        };
        ctx.execute_activity(
            ServerActivities::skip_audit_synthesizer,
            SkipSynthesizerInput {
                review_id: coords.review_id.to_string(),
                audit_id: coords.audit_id.to_string(),
                reason: reason.to_string(),
            },
            server_activity_options(),
        )
        .await
        .map_err(|err| {
            if is_cancelled(ctx, &err) {
                WorkflowTermination::cancelled()
            } else {
                WorkflowTermination::from(err)
            }
        })?;
        return Ok(());
    }

    let synth_output = match ctx
        .execute_activity(
            RemoteReviewerActivities::run_synthesizer,
            SynthesizerActivityInput {
                review_id: coords.review_id.to_string(),
                audit_id: coords.audit_id.to_string(),
                revision: coords.revision,
                mode: coords.mode,
                base_revision: coords.base_revision,
                model: MODEL_GEMINI_HELIUM_MEDIUM.to_string(),
                reasoning_effort: EFFORT_MEDIUM.to_string(),
            },
            planner_or_synth_activity_options(),
        )
        .await
    {
        Ok(res) => res.output,
        Err(err) if is_cancelled(ctx, &err) => return Err(WorkflowTermination::cancelled()),
        Err(err) => SynthesizerOutput {
            failed_message: err.to_string(),
            ..Default::default()
        },
    };

    if synth_output.failed_message.is_empty() && !synth_output.session_id.is_empty() {
        node_sessions.insert(
            NODE_KEY_SYNTHESIZER.to_string(),
            synth_output.session_id.clone(),
        );
    }

    ctx.execute_activity(
        ServerActivities::apply_audit_synthesis,
        ApplyAuditSynthesisInput {
            review_id: coords.review_id.to_string(),
            audit_id: coords.audit_id.to_string(),
            output: synth_output,
        },
        server_activity_options(),
    )
    .await
    .map_err(|err| {
        if is_cancelled(ctx, &err) {
            WorkflowTermination::cancelled()
        } else {
            WorkflowTermination::from(err)
        }
    })?;

    Ok(())
}

async fn apply_plan_activity<W>(
    ctx: &WorkflowContext<W>,
    coords: &AuditRunCoordinates<'_>,
    gate: &AuditGateResult,
    plan: &AuditPlan,
    planner_session_id: String,
    planner_error: String,
) -> WorkflowResult<()> {
    ctx.execute_activity(
        ServerActivities::apply_audit_plan,
        ApplyAuditPlanInput {
            review_id: coords.review_id.to_string(),
            audit_id: coords.audit_id.to_string(),
            gate: gate.clone(),
            plan: plan.clone(),
            planner_session_id,
            planner_error,
        },
        server_activity_options(),
    )
    .await
    .map_err(|err| {
        if is_cancelled(ctx, &err) {
            WorkflowTermination::cancelled()
        } else {
            WorkflowTermination::from(err)
        }
    })?;
    Ok(())
}

fn record_outcome(
    outcome: NodeRunOutcome,
    node_sessions: &mut BTreeMap<String, String>,
    failed_nodes: &mut BTreeMap<String, FailedReviewerRun>,
) {
    if let Some(err) = outcome.error {
        failed_nodes.insert(
            outcome.node_key.clone(),
            FailedReviewerRun {
                reviewer: outcome.reviewer,
                node_key: outcome.node_key,
                error: err,
            },
        );
    } else {
        failed_nodes.remove(&outcome.node_key);
        if let Some(sid) = outcome.session_id {
            node_sessions.insert(outcome.node_key, sid);
        }
    }
}

/// Bounded workflow executing one full or delta multi-agent Review Graph audit.
#[workflow]
#[derive(Default)]
pub struct ReviewAuditWorkflow;

#[workflow_methods]
impl ReviewAuditWorkflow {
    /// Runs gate, reviewers/specialists, anchor validation, synthesis, and finalization.
    #[run]
    pub async fn run(
        ctx: &mut WorkflowContext<Self>,
        input: ReviewAuditWorkflowInput,
    ) -> WorkflowResult<ReviewAuditWorkflowOutput> {
        let ctx_ref: &WorkflowContext<Self> = ctx;
        let coords = AuditRunCoordinates {
            audit_id: &input.audit_id,
            review_id: &input.review_id,
            revision: input.revision,
            mode: input.mode,
            base_revision: input.base_revision,
        };
        let included = resolve_included_reviewers(&input.reviewers);
        let mut node_sessions = input.node_sessions.clone();
        let mut failed_nodes: BTreeMap<String, FailedReviewerRun> = BTreeMap::new();

        let gate = ctx_ref
            .execute_activity(
                ServerActivities::plan_audit_gate,
                PlanAuditGateInput {
                    review_id: coords.review_id.to_string(),
                    audit_id: coords.audit_id.to_string(),
                    revision: coords.revision,
                    mode: coords.mode,
                    base_revision: coords.base_revision,
                },
                server_activity_options(),
            )
            .await
            .map_err(|err| {
                if is_cancelled(ctx_ref, &err) {
                    WorkflowTermination::cancelled()
                } else {
                    WorkflowTermination::from(err)
                }
            })?;

        if gate.tiny_diff {
            if included.agy {
                let plan = build_deterministic_fallback_plan(&gate, "");
                apply_plan_activity(ctx_ref, &coords, &gate, &plan, String::new(), String::new())
                    .await?;
            } else {
                let plan = AuditPlan {
                    tiny_diff: true,
                    summary: "codex-only review".to_string(),
                    ..Default::default()
                };
                apply_plan_activity(ctx_ref, &coords, &gate, &plan, String::new(), String::new())
                    .await?;
            }

            let codex_fut = async {
                if included.codex {
                    let spec = codex_full_node_spec();
                    let prior = prior_session_for_node(&node_sessions, &spec);
                    execute_reviewer_node(ctx_ref, &coords, spec, prior)
                        .await
                        .map(Some)
                } else {
                    Ok(None)
                }
            };
            let agy_fut = async {
                if included.agy {
                    let spec = agy_general_node_spec();
                    let prior = prior_session_for_node(&node_sessions, &spec);
                    execute_reviewer_node(ctx_ref, &coords, spec, prior)
                        .await
                        .map(Some)
                } else {
                    Ok(None)
                }
            };
            let (codex_res, agy_res) = join!(codex_fut, agy_fut);
            if let Some(outcome) = codex_res? {
                record_outcome(outcome, &mut node_sessions, &mut failed_nodes);
            }
            if let Some(outcome) = agy_res? {
                record_outcome(outcome, &mut node_sessions, &mut failed_nodes);
            }
        } else if !included.agy {
            let plan = AuditPlan {
                summary: "codex-only review".to_string(),
                ..Default::default()
            };
            apply_plan_activity(ctx_ref, &coords, &gate, &plan, String::new(), String::new())
                .await?;
            if included.codex {
                let spec = codex_full_node_spec();
                let prior = prior_session_for_node(&node_sessions, &spec);
                let outcome = execute_reviewer_node(ctx_ref, &coords, spec, prior).await?;
                record_outcome(outcome, &mut node_sessions, &mut failed_nodes);
            }
        } else {
            let codex_prior = prior_session_for_node(&node_sessions, &codex_full_node_spec());
            let prior_sessions_snapshot = node_sessions.clone();

            let codex_fut = async {
                if included.codex {
                    execute_reviewer_node(ctx_ref, &coords, codex_full_node_spec(), codex_prior)
                        .await
                        .map(Some)
                } else {
                    Ok(None)
                }
            };
            let agy_fut = async {
                let (plan, planner_session_id, planner_error) = match ctx_ref
                    .execute_activity(
                        RemoteReviewerActivities::run_planner,
                        planner_input_from_gate(&coords, &gate),
                        planner_or_synth_activity_options(),
                    )
                    .await
                {
                    Ok(plan_out) => match validate_audit_plan(&plan_out.plan, &gate) {
                        Ok(valid) => (valid, plan_out.session_id, String::new()),
                        Err(val_err) => {
                            let fallback = build_deterministic_fallback_plan(&gate, &val_err);
                            (fallback, plan_out.session_id, val_err)
                        }
                    },
                    Err(err) if is_cancelled(ctx_ref, &err) => {
                        return Err(WorkflowTermination::cancelled());
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        let fallback = build_deterministic_fallback_plan(&gate, &msg);
                        (fallback, String::new(), msg)
                    }
                };

                apply_plan_activity(
                    ctx_ref,
                    &coords,
                    &gate,
                    &plan,
                    planner_session_id,
                    planner_error,
                )
                .await?;

                let specialist_futs: Vec<_> = plan
                    .selected
                    .iter()
                    .map(|planned| {
                        let spec = specialist_node_spec(planned);
                        let prior = prior_session_for_node(&prior_sessions_snapshot, &spec);
                        execute_reviewer_node(ctx_ref, &coords, spec, prior)
                    })
                    .collect();
                let specialist_results = join_all(specialist_futs).await;
                let mut outcomes = Vec::with_capacity(specialist_results.len());
                for res in specialist_results {
                    outcomes.push(res?);
                }
                Ok(outcomes)
            };

            let (codex_res, agy_res) = join!(codex_fut, agy_fut);
            if let Some(outcome) = codex_res? {
                record_outcome(outcome, &mut node_sessions, &mut failed_nodes);
            }
            for outcome in agy_res? {
                record_outcome(outcome, &mut node_sessions, &mut failed_nodes);
            }
        }

        run_anchor_and_synthesis(ctx_ref, &coords, included.agy, &mut node_sessions).await?;

        let failed_reviewers: Vec<FailedReviewerRun> = failed_nodes.values().cloned().collect();
        let finalized = ctx_ref
            .execute_activity(
                ServerActivities::finalize_audit,
                FinalizeAuditInput {
                    review_id: coords.review_id.to_string(),
                    audit_id: coords.audit_id.to_string(),
                    failed_reviewers,
                },
                server_activity_options(),
            )
            .await
            .map_err(|err| {
                if is_cancelled(ctx_ref, &err) {
                    WorkflowTermination::cancelled()
                } else {
                    WorkflowTermination::from(err)
                }
            })?;

        for (nk, sid) in finalized.completed_node_sessions {
            node_sessions.entry(nk).or_insert(sid);
        }

        let failed_messages = failed_nodes
            .into_iter()
            .map(|(k, v)| (k, v.error))
            .collect();

        Ok(ReviewAuditWorkflowOutput {
            audit_id: input.audit_id,
            status: finalized.status,
            node_sessions,
            failed_nodes: failed_messages,
        })
    }
}

/// Bounded workflow retrying one failed audit node followed by anchor validation, synthesis, and finalization.
#[workflow]
#[derive(Default)]
pub struct RetryAuditNodeWorkflow;

#[workflow_methods]
impl RetryAuditNodeWorkflow {
    /// Retries one failed node and re-finalizes the audit.
    #[run]
    pub async fn run(
        ctx: &mut WorkflowContext<Self>,
        input: RetryAuditNodeWorkflowInput,
    ) -> WorkflowResult<ReviewAuditWorkflowOutput> {
        let ctx_ref: &WorkflowContext<Self> = ctx;
        let coords = AuditRunCoordinates {
            audit_id: &input.audit_id,
            review_id: &input.review_id,
            revision: input.revision,
            mode: input.mode,
            base_revision: input.base_revision,
        };
        let mut node_sessions = BTreeMap::new();
        let mut failed_nodes: BTreeMap<String, FailedReviewerRun> = BTreeMap::new();

        if input.node_spec.node_key != NODE_KEY_SYNTHESIZER {
            let outcome =
                execute_reviewer_node(ctx_ref, &coords, input.node_spec, input.prior_session_id)
                    .await?;
            record_outcome(outcome, &mut node_sessions, &mut failed_nodes);
        }

        run_anchor_and_synthesis(ctx_ref, &coords, input.include_agy, &mut node_sessions).await?;

        let failed_reviewers: Vec<FailedReviewerRun> = failed_nodes.values().cloned().collect();
        let finalized = ctx_ref
            .execute_activity(
                ServerActivities::finalize_audit,
                FinalizeAuditInput {
                    review_id: coords.review_id.to_string(),
                    audit_id: coords.audit_id.to_string(),
                    failed_reviewers,
                },
                server_activity_options(),
            )
            .await
            .map_err(|err| {
                if is_cancelled(ctx_ref, &err) {
                    WorkflowTermination::cancelled()
                } else {
                    WorkflowTermination::from(err)
                }
            })?;

        for (nk, sid) in finalized.completed_node_sessions {
            node_sessions.entry(nk).or_insert(sid);
        }

        let failed_messages = failed_nodes
            .into_iter()
            .map(|(k, v)| (k, v.error))
            .collect();

        Ok(ReviewAuditWorkflowOutput {
            audit_id: input.audit_id,
            status: finalized.status,
            node_sessions,
            failed_nodes: failed_messages,
        })
    }
}
