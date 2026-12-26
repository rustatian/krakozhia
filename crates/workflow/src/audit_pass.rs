//! Straight-line child workflow `AuditPassWorkflow` executing one deterministic revision audit pass.

use std::cell::RefCell;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use futures::future::join_all;
use krakozhia_protocol::audit::{
    ReviewAuditRun, ReviewAuditRunStatus, ReviewModelConfig, ReviewStep, SpecialistLens,
};
use krakozhia_protocol::finding::{
    ReviewFinding, ReviewFindingHumanDecision, ReviewFindingTriageStatus,
};
use krakozhia_protocol::temporal::{
    AuditPassWorkflowInput, AuditPassWorkflowOutput, AuditProgress, ERR_TYPE_AUTH_EXPIRED,
    ERR_TYPE_INVALID_INPUT, GeneralReviewInput, PlanOutcome, PlanReviewInput, REVIEW_WORKER_QUEUE,
    ReviewActivityContext, SpecialistReviewInput, StepOutcome, SynthesisOutcome, SynthesizeInput,
    WORKFLOW_AUDIT_PASS,
};
use temporalio_common::RetryPolicy;
use temporalio_macros::{workflow, workflow_methods};
use temporalio_sdk::{
    ActivityCancellationType, ActivityCloseTimeouts, ActivityExecutionError, ActivityOptions,
    SignalWorkflowOptions, WorkflowCancellationToken, WorkflowContext, WorkflowContextView,
    WorkflowResult, WorkflowTermination,
};
use temporalio_workflow::NamespacedWorkflowInfo;

use crate::activities::RemoteReviewActivities;
use crate::review::ReviewWorkflow;
use crate::review::render::apply_synthesis_output;

const REVIEWER_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(60);
const REVIEWER_START_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const REVIEWER_SCHEDULE_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(45 * 60);
const PLANNER_SYNTH_START_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const PLANNER_SYNTH_SCHEDULE_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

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

    /// Executes the deterministic audit pipeline and returns final runs and synthesized findings.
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
    async fn emit_progress(&self, progress: AuditProgress);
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
    ActivityOptions::with_close_timeouts(ActivityCloseTimeouts::ScheduleAndStartToClose {
        schedule_to_close: REVIEWER_SCHEDULE_TO_CLOSE_TIMEOUT,
        start_to_close: REVIEWER_START_TO_CLOSE_TIMEOUT,
    })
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
    ActivityOptions::with_close_timeouts(ActivityCloseTimeouts::ScheduleAndStartToClose {
        schedule_to_close: PLANNER_SYNTH_SCHEDULE_TO_CLOSE_TIMEOUT,
        start_to_close: PLANNER_SYNTH_START_TO_CLOSE_TIMEOUT,
    })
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

    async fn emit_progress(&self, progress: AuditProgress) {
        let Some(parent) = self.parent.as_ref() else {
            return;
        };
        let handle = self
            .ctx
            .external_workflow(parent.workflow_id(), Some(parent.run_id().to_string()));
        let _ = handle
            .signal(
                ReviewWorkflow::audit_progress,
                progress,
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

struct PassRunTracker {
    audit_id: String,
    models: ReviewModelConfig,
    next_run_id: i64,
    runs: Vec<ReviewAuditRun>,
}

impl PassRunTracker {
    fn new(audit_id: String, models: ReviewModelConfig) -> Self {
        Self {
            audit_id,
            models,
            next_run_id: 1,
            runs: Vec::new(),
        }
    }

    fn upsert(&mut self, step: ReviewStep, now: DateTime<Utc>) -> &mut ReviewAuditRun {
        if let Some(idx) = self.runs.iter().position(|r| r.node_key == step.node_key()) {
            return &mut self.runs[idx];
        }
        let id = self.next_run_id;
        self.next_run_id += 1;
        let idx = self.runs.len();
        self.runs.push(ReviewAuditRun::queued(
            id,
            &self.audit_id,
            step,
            &self.models,
            now,
        ));
        &mut self.runs[idx]
    }

    fn mark_running(&mut self, step: ReviewStep, stage: &str, now: DateTime<Utc>) -> AuditProgress {
        let run = self.upsert(step, now);
        run.status = ReviewAuditRunStatus::Running;
        run.stage_message = stage.to_string();
        run.started_at.get_or_insert(now);
        run.updated_at = now;
        self.progress(false)
    }

    fn record_plan(&mut self, plan: &PlanOutcome, now: DateTime<Utc>) -> AuditProgress {
        let planner = self.upsert(ReviewStep::Planner, now);
        planner.status = ReviewAuditRunStatus::Completed;
        planner.stage_message = if plan.used_fallback {
            "Fallback plan".to_string()
        } else {
            "Completed".to_string()
        };
        planner.error_message = plan.error_message.clone();
        planner.started_at = plan.started_at.or(planner.started_at);
        planner.finished_at = plan.finished_at.or(Some(now));
        planner.updated_at = now;

        for sk in &plan.skipped {
            let run = self.upsert(sk.lens.to_step(), now);
            run.status = ReviewAuditRunStatus::Skipped;
            run.skip_reason = sk.reason.clone();
            run.stage_message = "Skipped".to_string();
            run.updated_at = now;
        }
        for sp in &plan.steps {
            let run = self.upsert(sp.lens.to_step(), now);
            run.assigned_skills = sp.assigned_skills.clone();
            run.updated_at = now;
        }
        self.progress(true)
    }

    fn record_planner_failed(&mut self, error: &str, now: DateTime<Utc>) -> AuditProgress {
        let planner = self.upsert(ReviewStep::Planner, now);
        planner.status = ReviewAuditRunStatus::Failed;
        planner.stage_message = "Failed".to_string();
        planner.error_message = error.to_string();
        planner.finished_at = Some(now);
        planner.updated_at = now;
        self.progress(true)
    }

    fn record_step(&mut self, outcome: &StepOutcome, now: DateTime<Utc>) -> AuditProgress {
        match outcome {
            StepOutcome::Succeeded {
                step,
                findings,
                started_at,
                finished_at,
            } => {
                let run = self.upsert(*step, now);
                run.status = ReviewAuditRunStatus::Completed;
                run.stage_message = "Completed".to_string();
                run.raw_finding_count = i32::try_from(findings.len()).unwrap_or(i32::MAX);
                run.started_at = (*started_at).or(run.started_at);
                run.finished_at = (*finished_at).or(Some(now));
                run.updated_at = now;
            }
            StepOutcome::Failed {
                step,
                error,
                started_at,
                finished_at,
            } => {
                let run = self.upsert(*step, now);
                run.status = ReviewAuditRunStatus::Failed;
                run.stage_message = "Failed".to_string();
                run.error_message = error.clone();
                run.started_at = (*started_at).or(run.started_at);
                run.finished_at = (*finished_at).or(Some(now));
                run.updated_at = now;
            }
        }
        self.progress(true)
    }

    fn record_synth(&mut self, outcome: &SynthesisOutcome, now: DateTime<Utc>) -> AuditProgress {
        let run = self.upsert(ReviewStep::Synthesizer, now);
        match outcome {
            SynthesisOutcome::Succeeded {
                started_at,
                finished_at,
                ..
            } => {
                run.status = ReviewAuditRunStatus::Completed;
                run.stage_message = "Completed".to_string();
                run.started_at = (*started_at).or(run.started_at);
                run.finished_at = (*finished_at).or(Some(now));
            }
            SynthesisOutcome::Failed {
                error,
                started_at,
                finished_at,
            } => {
                run.status = ReviewAuditRunStatus::Failed;
                run.stage_message = "Failed".to_string();
                run.error_message = error.clone();
                run.started_at = (*started_at).or(run.started_at);
                run.finished_at = (*finished_at).or(Some(now));
            }
            SynthesisOutcome::Skipped { reason } => {
                run.status = ReviewAuditRunStatus::Skipped;
                run.stage_message = "Skipped".to_string();
                run.skip_reason = reason.clone();
            }
        }
        run.updated_at = now;
        self.progress(true)
    }

    fn progress(&self, update_memo: bool) -> AuditProgress {
        AuditProgress {
            audit_id: self.audit_id.clone(),
            runs: self.runs.clone(),
            update_memo,
        }
    }
}

struct ReviewStageResult {
    outcomes: Vec<StepOutcome>,
    planner_error: Option<String>,
    cancelled: bool,
}

/// Runs Stage 1 planning, parallel specialist (or general) reviews, and Stage 2 synthesis.
pub(crate) async fn execute_audit_pass<O: AuditOps>(
    ops: &O,
    input: &AuditPassWorkflowInput,
) -> AuditPassWorkflowOutput {
    let ctx = &input.ctx;
    let tracker = RefCell::new(PassRunTracker::new(
        ctx.audit_id.clone(),
        ctx.models.clone(),
    ));
    let stage = run_review_stage(ops, ctx, &tracker).await;
    let cancelled = ops.is_cancelled() || stage.cancelled;

    if let Some(planner_error) = stage.planner_error {
        return AuditPassWorkflowOutput {
            runs: tracker.into_inner().runs,
            findings: Vec::new(),
            summary_md: String::new(),
            error_message: planner_error,
            any_succeeded: false,
            any_failed: true,
            next_finding_id: input.next_finding_id.max(1),
            cancelled,
        };
    }

    let any_succeeded = stage
        .outcomes
        .iter()
        .any(|o| matches!(o, StepOutcome::Succeeded { .. }));
    let any_failed = stage
        .outcomes
        .iter()
        .any(|o| matches!(o, StepOutcome::Failed { .. }));

    let now = ops.now();
    let mut assembled = build_findings(ctx, &stage.outcomes, input.next_finding_id, now);
    let mut summary_md = String::new();
    let mut synth_cancelled = false;

    if !cancelled && any_succeeded {
        if assembled.findings.is_empty() {
            let skipped = SynthesisOutcome::Skipped {
                reason: "no findings to synthesize".to_string(),
            };
            let progress = tracker.borrow_mut().record_synth(&skipped, now);
            ops.emit_progress(progress).await;
        } else {
            let running = tracker.borrow_mut().mark_running(
                ReviewStep::Synthesizer,
                "Synthesizing findings",
                ops.now(),
            );
            ops.emit_progress(running).await;
            match ops
                .synthesize_findings(SynthesizeInput {
                    ctx: ctx.clone(),
                    findings: assembled.findings.clone(),
                })
                .await
            {
                Ok(out) => {
                    let at = ops.now();
                    if let SynthesisOutcome::Succeeded { output: synth, .. } = &out {
                        apply_synthesis_output(&mut assembled.findings, synth, at);
                        summary_md = synth.summary_md.clone();
                    }
                    let progress = tracker.borrow_mut().record_synth(&out, at);
                    ops.emit_progress(progress).await;
                }
                Err(AuditOpError::Cancelled) => {
                    synth_cancelled = true;
                }
                Err(AuditOpError::Failed(error)) => {
                    let failed = SynthesisOutcome::Failed {
                        error,
                        started_at: None,
                        finished_at: None,
                    };
                    let progress = tracker.borrow_mut().record_synth(&failed, ops.now());
                    ops.emit_progress(progress).await;
                }
            }
        }
    }

    let error_message = if any_failed && !any_succeeded {
        stage
            .outcomes
            .iter()
            .find_map(|o| match o {
                StepOutcome::Failed { error, .. } if !error.trim().is_empty() => {
                    Some(error.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| "all reviewer steps failed".to_string())
    } else {
        String::new()
    };

    AuditPassWorkflowOutput {
        runs: tracker.into_inner().runs,
        findings: assembled.findings,
        summary_md,
        error_message,
        any_succeeded,
        any_failed,
        next_finding_id: assembled.next_finding_id,
        cancelled: cancelled || synth_cancelled,
    }
}

async fn run_review_stage<O: AuditOps>(
    ops: &O,
    ctx: &ReviewActivityContext,
    tracker: &RefCell<PassRunTracker>,
) -> ReviewStageResult {
    if ctx.gate.tiny_diff {
        return run_general_stage(ops, ctx, tracker).await;
    }

    let running = tracker.borrow_mut().mark_running(
        ReviewStep::Planner,
        "Planning specialist graph",
        ops.now(),
    );
    ops.emit_progress(running).await;

    let plan = match ops.plan_review(PlanReviewInput { ctx: ctx.clone() }).await {
        Ok(plan) => plan,
        Err(AuditOpError::Cancelled) => {
            return ReviewStageResult {
                outcomes: Vec::new(),
                planner_error: None,
                cancelled: true,
            };
        }
        Err(AuditOpError::Failed(error)) => {
            let progress = tracker
                .borrow_mut()
                .record_planner_failed(&error, ops.now());
            ops.emit_progress(progress).await;
            return ReviewStageResult {
                outcomes: Vec::new(),
                planner_error: Some(error),
                cancelled: false,
            };
        }
    };

    let planned = tracker.borrow_mut().record_plan(&plan, ops.now());
    ops.emit_progress(planned).await;

    if plan.steps.is_empty() {
        return run_general_stage(ops, ctx, tracker).await;
    }

    let futs = plan.steps.iter().map(|sp| async {
        let step = sp.lens.to_step();
        let running = tracker
            .borrow_mut()
            .mark_running(step, "Running", ops.now());
        ops.emit_progress(running).await;
        let res = ops
            .review_specialist(
                sp.lens,
                SpecialistReviewInput {
                    ctx: ctx.clone(),
                    focus_bullets: sp.focus_bullets.clone(),
                    assigned_skills: sp.assigned_skills.clone(),
                },
            )
            .await;
        let outcome = unwrap_step_result(step, res)?;
        let done = tracker.borrow_mut().record_step(&outcome, ops.now());
        ops.emit_progress(done).await;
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
        outcomes,
        planner_error: None,
        cancelled: any_cancelled,
    }
}

async fn run_general_stage<O: AuditOps>(
    ops: &O,
    ctx: &ReviewActivityContext,
    tracker: &RefCell<PassRunTracker>,
) -> ReviewStageResult {
    let running =
        tracker
            .borrow_mut()
            .mark_running(ReviewStep::General, "Running general review", ops.now());
    ops.emit_progress(running).await;
    let res = ops
        .review_general(GeneralReviewInput { ctx: ctx.clone() })
        .await;
    match unwrap_step_result(ReviewStep::General, res) {
        Some(outcome) => {
            let done = tracker.borrow_mut().record_step(&outcome, ops.now());
            ops.emit_progress(done).await;
            ReviewStageResult {
                outcomes: vec![outcome],
                planner_error: None,
                cancelled: false,
            }
        }
        None => ReviewStageResult {
            outcomes: Vec::new(),
            planner_error: None,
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
