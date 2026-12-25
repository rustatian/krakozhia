//! Straight-line child workflow `AuditPassWorkflow` executing one deterministic revision audit pass.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use futures::future::join_all;
use krakozhia_protocol::audit::{ReviewStep, SpecialistLens};
use krakozhia_protocol::finding::{
    ReviewFinding, ReviewFindingHumanDecision, ReviewFindingTriageStatus,
};
use krakozhia_protocol::temporal::{
    AuditPassWorkflowInput, AuditPassWorkflowOutput, AuditProgressEvent, ERR_TYPE_AUTH_EXPIRED,
    ERR_TYPE_INVALID_INPUT, GeneralReviewInput, PlanOutcome, PlanReviewInput, REVIEW_WORKER_QUEUE,
    ReviewActivityContext, SpecialistReviewInput, StepOutcome, SynthesisOutcome, SynthesizeInput,
    WORKFLOW_AUDIT_PASS,
};
use temporalio_common::RetryPolicy;
use temporalio_macros::{workflow, workflow_methods};
use temporalio_sdk::{
    ActivityCancellationType, ActivityExecutionError, ActivityOptions, SignalWorkflowOptions,
    WorkflowCancellationToken, WorkflowContext, WorkflowContextView, WorkflowResult,
    WorkflowTermination,
};
use temporalio_workflow::NamespacedWorkflowInfo;

use super::activities::RemoteReviewActivities;
use super::review::ReviewWorkflow;

const REVIEWER_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(60);
const REVIEWER_START_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const PLANNER_SYNTH_START_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Deterministic child workflow running Planner -> Specialists (or General) -> Synthesizer for one revision.
#[workflow]
pub struct AuditPassWorkflow {
    input: AuditPassWorkflowInput,
}

#[workflow_methods]
impl AuditPassWorkflow {
    /// Initializes one revision audit pass from parent `ReviewWorkflow` input.
    #[init]
    fn new(_ctx: &WorkflowContextView, input: AuditPassWorkflowInput) -> Self {
        Self { input }
    }

    /// Executes the deterministic audit pipeline and returns all step outcomes and findings.
    #[run(name = WORKFLOW_AUDIT_PASS)]
    pub async fn run(ctx: &mut WorkflowContext<Self>) -> WorkflowResult<AuditPassWorkflowOutput> {
        let input = ctx.state(|s| s.input.clone());
        let ops = TemporalAuditOps {
            ctx,
            parent: ctx.info().parent(),
        };
        let output = execute_audit_pass(&ops, &input).await;
        if output.cancelled {
            return Err(WorkflowTermination::cancelled());
        }
        Ok(output)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AuditOpError {
    Cancelled,
    Failed(String),
}

pub(crate) trait AuditOps {
    async fn plan_review(&self, input: PlanReviewInput) -> Result<PlanOutcome, AuditOpError>;
    async fn review_general(&self, input: GeneralReviewInput) -> Result<StepOutcome, AuditOpError>;
    async fn review_specialist(
        &self,
        lens: SpecialistLens,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, AuditOpError>;
    async fn synthesize_findings(
        &self,
        input: SynthesizeInput,
    ) -> Result<SynthesisOutcome, AuditOpError>;
    async fn emit_progress(&self, event: AuditProgressEvent);
    fn is_cancelled(&self) -> bool;
    fn now(&self) -> DateTime<Utc>;
}

struct TemporalAuditOps<'a, W> {
    ctx: &'a WorkflowContext<W>,
    parent: Option<NamespacedWorkflowInfo>,
}

impl<'a, W> TemporalAuditOps<'a, W> {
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

fn reviewer_activity_options(token: WorkflowCancellationToken) -> ActivityOptions {
    ActivityOptions::with_start_to_close_timeout(REVIEWER_START_TO_CLOSE_TIMEOUT)
        .task_queue(REVIEW_WORKER_QUEUE.to_string())
        .heartbeat_timeout(REVIEWER_HEARTBEAT_TIMEOUT)
        .cancellation_token(token)
        .cancellation_type(ActivityCancellationType::TryCancel)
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

fn planner_or_synth_activity_options(token: WorkflowCancellationToken) -> ActivityOptions {
    ActivityOptions::with_start_to_close_timeout(PLANNER_SYNTH_START_TO_CLOSE_TIMEOUT)
        .task_queue(REVIEW_WORKER_QUEUE.to_string())
        .heartbeat_timeout(REVIEWER_HEARTBEAT_TIMEOUT)
        .cancellation_token(token)
        .cancellation_type(ActivityCancellationType::TryCancel)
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

impl AuditOps for TemporalAuditOps<'_, AuditPassWorkflow> {
    async fn plan_review(&self, input: PlanReviewInput) -> Result<PlanOutcome, AuditOpError> {
        self.ctx
            .execute_activity(
                RemoteReviewActivities::plan_review,
                input,
                planner_or_synth_activity_options(self.ctx.cancellation_token()),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn review_general(&self, input: GeneralReviewInput) -> Result<StepOutcome, AuditOpError> {
        self.ctx
            .execute_activity(
                RemoteReviewActivities::review_general,
                input,
                reviewer_activity_options(self.ctx.cancellation_token()),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn review_specialist(
        &self,
        lens: SpecialistLens,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, AuditOpError> {
        let opts = reviewer_activity_options(self.ctx.cancellation_token());
        let res = match lens {
            SpecialistLens::CorrectnessSecurity => {
                self.ctx
                    .execute_activity(
                        RemoteReviewActivities::review_correctness_security,
                        input,
                        opts,
                    )
                    .await
            }
            SpecialistLens::StandardsSimplification => {
                self.ctx
                    .execute_activity(
                        RemoteReviewActivities::review_standards_simplification,
                        input,
                        opts,
                    )
                    .await
            }
            SpecialistLens::TestsVerification => {
                self.ctx
                    .execute_activity(
                        RemoteReviewActivities::review_tests_verification,
                        input,
                        opts,
                    )
                    .await
            }
            SpecialistLens::PerformanceSystems => {
                self.ctx
                    .execute_activity(
                        RemoteReviewActivities::review_performance_systems,
                        input,
                        opts,
                    )
                    .await
            }
            SpecialistLens::InfraOps => {
                self.ctx
                    .execute_activity(RemoteReviewActivities::review_infra_ops, input, opts)
                    .await
            }
        };
        res.map_err(|err| self.map_err(err))
    }

    async fn synthesize_findings(
        &self,
        input: SynthesizeInput,
    ) -> Result<SynthesisOutcome, AuditOpError> {
        self.ctx
            .execute_activity(
                RemoteReviewActivities::synthesize_findings,
                input,
                planner_or_synth_activity_options(self.ctx.cancellation_token()),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn emit_progress(&self, event: AuditProgressEvent) {
        let Some(parent) = self.parent.as_ref() else {
            return;
        };
        let handle = self
            .ctx
            .external_workflow(parent.workflow_id(), Some(parent.run_id().to_string()));
        let _ = handle
            .signal(
                ReviewWorkflow::audit_progress,
                event,
                SignalWorkflowOptions::default(),
            )
            .await;
    }

    fn is_cancelled(&self) -> bool {
        self.ctx.cancellation_token().is_cancelled()
    }

    fn now(&self) -> DateTime<Utc> {
        system_time_to_utc(self.ctx.workflow_time())
    }
}

struct ReviewStageResult {
    plan: Option<PlanOutcome>,
    outcomes: Vec<StepOutcome>,
    cancelled: bool,
}

/// Runs Stage 1 planning, parallel specialist (or general) reviews, and Stage 2 synthesis.
pub(crate) async fn execute_audit_pass<O: AuditOps>(
    ops: &O,
    input: &AuditPassWorkflowInput,
) -> AuditPassWorkflowOutput {
    let ctx = &input.ctx;
    let stage = run_review_stage(ops, ctx, &input.prior_sessions).await;
    let cancelled = ops.is_cancelled() || stage.cancelled;

    let now = ops.now();
    let assembled = build_findings(ctx, &stage.outcomes, input.next_finding_id, now);
    let mut synth_cancelled = false;

    let synthesis = if cancelled {
        None
    } else if assembled.findings.is_empty() {
        let skipped = SynthesisOutcome::Skipped {
            reason: "no findings to synthesize".to_string(),
        };
        ops.emit_progress(AuditProgressEvent::SynthRecorded {
            audit_id: ctx.audit_id.clone(),
            outcome: skipped.clone(),
            at: now,
        })
        .await;
        Some(skipped)
    } else {
        ops.emit_progress(AuditProgressEvent::StepRunning {
            audit_id: ctx.audit_id.clone(),
            step: ReviewStep::Synthesizer,
            stage: "Synthesizing findings".to_string(),
            at: ops.now(),
        })
        .await;
        match ops
            .synthesize_findings(SynthesizeInput {
                ctx: ctx.clone(),
                findings: assembled.findings.clone(),
            })
            .await
        {
            Ok(out) => {
                ops.emit_progress(AuditProgressEvent::SynthRecorded {
                    audit_id: ctx.audit_id.clone(),
                    outcome: out.clone(),
                    at: ops.now(),
                })
                .await;
                Some(out)
            }
            Err(AuditOpError::Cancelled) => {
                synth_cancelled = true;
                None
            }
            Err(AuditOpError::Failed(error)) => {
                let failed = SynthesisOutcome::Failed {
                    error,
                    session_id: String::new(),
                    started_at: None,
                    finished_at: None,
                };
                ops.emit_progress(AuditProgressEvent::SynthRecorded {
                    audit_id: ctx.audit_id.clone(),
                    outcome: failed.clone(),
                    at: ops.now(),
                })
                .await;
                Some(failed)
            }
        }
    };

    AuditPassWorkflowOutput {
        plan: stage.plan,
        steps: stage.outcomes,
        findings: assembled.findings,
        synthesis,
        next_finding_id: assembled.next_finding_id,
        cancelled: cancelled || synth_cancelled,
    }
}

async fn run_review_stage<O: AuditOps>(
    ops: &O,
    ctx: &ReviewActivityContext,
    prior_sessions: &BTreeMap<String, String>,
) -> ReviewStageResult {
    if ctx.gate.tiny_diff {
        return run_general_stage(ops, ctx, prior_sessions).await;
    }

    ops.emit_progress(AuditProgressEvent::StepRunning {
        audit_id: ctx.audit_id.clone(),
        step: ReviewStep::Planner,
        stage: "Planning specialist graph".to_string(),
        at: ops.now(),
    })
    .await;

    let plan = match ops.plan_review(PlanReviewInput { ctx: ctx.clone() }).await {
        Ok(plan) => plan,
        Err(AuditOpError::Cancelled) => {
            return ReviewStageResult {
                plan: None,
                outcomes: Vec::new(),
                cancelled: true,
            };
        }
        Err(AuditOpError::Failed(error)) => {
            let failed = StepOutcome::Failed {
                step: ReviewStep::Planner,
                error,
                session_id: String::new(),
                started_at: None,
                finished_at: None,
            };
            ops.emit_progress(AuditProgressEvent::StepRecorded {
                audit_id: ctx.audit_id.clone(),
                outcome: failed.clone(),
                at: ops.now(),
            })
            .await;
            return ReviewStageResult {
                plan: None,
                outcomes: vec![failed],
                cancelled: false,
            };
        }
    };

    ops.emit_progress(AuditProgressEvent::PlanRecorded {
        audit_id: ctx.audit_id.clone(),
        plan: plan.clone(),
        at: ops.now(),
    })
    .await;

    if plan.steps.is_empty() {
        let mut general = run_general_stage(ops, ctx, prior_sessions).await;
        general.plan = Some(plan);
        return general;
    }

    let futs = plan.steps.iter().map(|sp| async {
        let step = sp.lens.to_step();
        ops.emit_progress(AuditProgressEvent::StepRunning {
            audit_id: ctx.audit_id.clone(),
            step,
            stage: "Running".to_string(),
            at: ops.now(),
        })
        .await;
        let prior = prior_sessions
            .get(step.node_key())
            .cloned()
            .unwrap_or_default();
        let res = ops
            .review_specialist(
                sp.lens,
                SpecialistReviewInput {
                    ctx: ctx.clone(),
                    focus_bullets: sp.focus_bullets.clone(),
                    assigned_skills: sp.assigned_skills.clone(),
                    prior_session_id: prior,
                },
            )
            .await;
        let outcome = unwrap_step_result(step, res)?;
        ops.emit_progress(AuditProgressEvent::StepRecorded {
            audit_id: ctx.audit_id.clone(),
            outcome: outcome.clone(),
            at: ops.now(),
        })
        .await;
        Some(outcome)
    });

    let joined = join_all(futs).await;
    let mut outcomes = Vec::with_capacity(joined.len());
    let mut any_cancelled = false;
    for res in joined {
        match res {
            Some(outcome) => outcomes.push(outcome),
            None => any_cancelled = true,
        }
    }
    ReviewStageResult {
        plan: Some(plan),
        outcomes,
        cancelled: any_cancelled,
    }
}

async fn run_general_stage<O: AuditOps>(
    ops: &O,
    ctx: &ReviewActivityContext,
    prior_sessions: &BTreeMap<String, String>,
) -> ReviewStageResult {
    ops.emit_progress(AuditProgressEvent::StepRunning {
        audit_id: ctx.audit_id.clone(),
        step: ReviewStep::General,
        stage: "Running general review".to_string(),
        at: ops.now(),
    })
    .await;
    let prior = prior_sessions
        .get(ReviewStep::General.node_key())
        .cloned()
        .unwrap_or_default();
    let res = ops
        .review_general(GeneralReviewInput {
            ctx: ctx.clone(),
            prior_session_id: prior,
        })
        .await;
    match unwrap_step_result(ReviewStep::General, res) {
        Some(outcome) => {
            ops.emit_progress(AuditProgressEvent::StepRecorded {
                audit_id: ctx.audit_id.clone(),
                outcome: outcome.clone(),
                at: ops.now(),
            })
            .await;
            ReviewStageResult {
                plan: None,
                outcomes: vec![outcome],
                cancelled: false,
            }
        }
        None => ReviewStageResult {
            plan: None,
            outcomes: Vec::new(),
            cancelled: true,
        },
    }
}

fn unwrap_step_result(
    step: ReviewStep,
    res: Result<StepOutcome, AuditOpError>,
) -> Option<StepOutcome> {
    match res {
        Ok(outcome) => Some(outcome),
        Err(AuditOpError::Cancelled) => None,
        Err(AuditOpError::Failed(error)) => Some(StepOutcome::Failed {
            step,
            error,
            session_id: String::new(),
            started_at: None,
            finished_at: None,
        }),
    }
}

struct AssembledFindings {
    findings: Vec<ReviewFinding>,
    next_finding_id: i64,
}

fn build_findings(
    ctx: &ReviewActivityContext,
    steps: &[StepOutcome],
    start_id: i64,
    now: DateTime<Utc>,
) -> AssembledFindings {
    let mut next_id = start_id.max(1);
    let mut findings = Vec::new();
    for outcome in steps {
        if let StepOutcome::Succeeded {
            step,
            findings: raw,
            ..
        } = outcome
        {
            for vf in raw {
                let id = next_id;
                next_id += 1;
                findings.push(ReviewFinding {
                    id,
                    audit_id: ctx.audit_id.clone(),
                    review_id: ctx.review_id.clone(),
                    revision: ctx.revision,
                    reviewer: step.reviewer().to_string(),
                    node_key: step.node_key().to_string(),
                    found_by_nodes: vec![step.node_key().to_string()],
                    anchor_verified: Some(vf.anchor_verified),
                    duplicate_of_id: None,
                    severity: vf.severity,
                    likelihood: vf.likelihood,
                    category: vf.category,
                    file_path: vf.file_path.clone(),
                    side: vf.side,
                    start_line: vf.start_line,
                    end_line: vf.end_line,
                    code_snippet: vf.code_snippet.clone(),
                    title: vf.title.clone(),
                    body_md: vf.body_md.clone(),
                    trigger_md: vf.trigger_md.clone(),
                    suggested_fix_md: vf.suggested_fix_md.clone(),
                    references: vf.references.clone(),
                    triage_status: ReviewFindingTriageStatus::Pending,
                    main_agent_note: String::new(),
                    human_decision: ReviewFindingHumanDecision::Pending,
                    fixed_in_revision: 0,
                    created_at: now,
                    updated_at: now,
                });
            }
        }
    }
    AssembledFindings {
        findings,
        next_finding_id: next_id,
    }
}

fn system_time_to_utc(raw: Option<SystemTime>) -> DateTime<Utc> {
    DateTime::<Utc>::from(raw.unwrap_or(UNIX_EPOCH))
}
