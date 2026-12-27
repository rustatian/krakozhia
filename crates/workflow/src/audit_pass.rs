//! Child workflow `AuditPassWorkflow` for one deterministic revision audit pass.

use std::cell::RefCell;
use std::time::Duration;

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
    SignalWorkflowOptions, WorkflowContext, WorkflowContextView, WorkflowResult,
    WorkflowTermination,
};
use temporalio_workflow::NamespacedWorkflowInfo;

use crate::activities::RemoteReviewActivities;
use crate::review::ReviewWorkflow;
use crate::review::render::apply_synthesis_output;
use crate::system_time_to_utc;

const REVIEWER_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(60);

struct ActivityProfile {
    schedule_to_close: Duration,
    start_to_close: Duration,
    initial_interval: Duration,
    maximum_interval: Duration,
    maximum_attempts: u32,
}

const REVIEWER_PROFILE: ActivityProfile = ActivityProfile {
    schedule_to_close: Duration::from_secs(45 * 60),
    start_to_close: Duration::from_secs(20 * 60),
    initial_interval: Duration::from_secs(10),
    maximum_interval: Duration::from_secs(120),
    maximum_attempts: 3,
};

const PLANNER_SYNTH_PROFILE: ActivityProfile = ActivityProfile {
    schedule_to_close: Duration::from_secs(15 * 60),
    start_to_close: Duration::from_secs(5 * 60),
    initial_interval: Duration::from_secs(5),
    maximum_interval: Duration::from_secs(60),
    maximum_attempts: 2,
};

/// Child workflow that runs planning, specialist or general review, and synthesis for one revision.
#[workflow]
pub struct AuditPassWorkflow {
    input: AuditPassWorkflowInput,
}

#[workflow_methods]
impl AuditPassWorkflow {
    #[init]
    fn new(_ctx: &WorkflowContextView, input: AuditPassWorkflowInput) -> Self {
        Self { input }
    }

    #[run(name = WORKFLOW_AUDIT_PASS)]
    pub async fn run(ctx: &mut WorkflowContext<Self>) -> WorkflowResult<AuditPassWorkflowOutput> {
        let input = ctx.state_mut(|s| std::mem::take(&mut s.input));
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

struct TemporalAuditOps<'a> {
    ctx: &'a WorkflowContext<AuditPassWorkflow>,
    parent: Option<NamespacedWorkflowInfo>,
}

impl TemporalAuditOps<'_> {
    fn map_err(&self, err: ActivityExecutionError) -> AuditOpError {
        if self.ctx.cancellation_token().is_cancelled() || err.as_cancelled().is_some() {
            AuditOpError::Cancelled
        } else {
            AuditOpError::Failed(err.to_string())
        }
    }

    fn opts(&self, profile: &ActivityProfile) -> ActivityOptions {
        ActivityOptions::with_close_timeouts(ActivityCloseTimeouts::ScheduleAndStartToClose {
            schedule_to_close: profile.schedule_to_close,
            start_to_close: profile.start_to_close,
        })
        .task_queue(REVIEW_WORKER_QUEUE.to_string())
        .heartbeat_timeout(REVIEWER_HEARTBEAT_TIMEOUT)
        .cancellation_token(self.ctx.cancellation_token())
        .cancellation_type(ActivityCancellationType::TryCancel)
        .retry_policy(
            RetryPolicy::builder()
                .initial_interval(profile.initial_interval)
                .backoff_coefficient(2.0)
                .maximum_interval(profile.maximum_interval)
                .maximum_attempts(profile.maximum_attempts)
                .non_retryable_error_types(vec![
                    ERR_TYPE_AUTH_EXPIRED.to_string(),
                    ERR_TYPE_INVALID_INPUT.to_string(),
                ])
                .build(),
        )
        .build()
    }
}

impl AuditOps for TemporalAuditOps<'_> {
    async fn plan_review(&self, input: PlanReviewInput) -> Result<PlanOutcome, AuditOpError> {
        self.ctx
            .execute_activity(
                RemoteReviewActivities::plan_review,
                input,
                self.opts(&PLANNER_SYNTH_PROFILE),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn review_general(&self, input: GeneralReviewInput) -> Result<StepOutcome, AuditOpError> {
        self.ctx
            .execute_activity(
                RemoteReviewActivities::review_general,
                input,
                self.opts(&REVIEWER_PROFILE),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn review_specialist(
        &self,
        lens: SpecialistLens,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, AuditOpError> {
        let opts = self.opts(&REVIEWER_PROFILE);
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
                self.opts(&PLANNER_SYNTH_PROFILE),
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

    fn mark_completed(
        &mut self,
        step: ReviewStep,
        started_at: Option<DateTime<Utc>>,
        finished_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> &mut ReviewAuditRun {
        let run = self.upsert(step, now);
        run.status = ReviewAuditRunStatus::Completed;
        run.stage_message = "Completed".to_string();
        run.started_at = started_at.or(run.started_at);
        run.finished_at = finished_at.or(Some(now));
        run.updated_at = now;
        run
    }

    fn mark_failed(
        &mut self,
        step: ReviewStep,
        error: &str,
        started_at: Option<DateTime<Utc>>,
        finished_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> AuditProgress {
        let run = self.upsert(step, now);
        run.status = ReviewAuditRunStatus::Failed;
        run.stage_message = "Failed".to_string();
        run.error_message = error.to_string();
        run.started_at = started_at.or(run.started_at);
        run.finished_at = finished_at.or(Some(now));
        run.updated_at = now;
        self.progress(true)
    }

    fn mark_skipped(&mut self, step: ReviewStep, reason: &str, now: DateTime<Utc>) {
        let run = self.upsert(step, now);
        run.status = ReviewAuditRunStatus::Skipped;
        run.stage_message = "Skipped".to_string();
        run.skip_reason = reason.to_string();
        run.updated_at = now;
    }

    fn record_plan(&mut self, plan: &PlanOutcome, now: DateTime<Utc>) -> AuditProgress {
        let planner =
            self.mark_completed(ReviewStep::Planner, plan.started_at, plan.finished_at, now);
        if plan.used_fallback {
            planner.stage_message = "Fallback plan".to_string();
        }
        planner.error_message = plan.error_message.clone();

        for sk in &plan.skipped {
            self.mark_skipped(sk.lens.to_step(), &sk.reason, now);
        }
        for sp in &plan.steps {
            let run = self.upsert(sp.lens.to_step(), now);
            run.assigned_skills = sp.assigned_skills.clone();
            run.updated_at = now;
        }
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
                let run = self.mark_completed(*step, *started_at, *finished_at, now);
                run.raw_finding_count = i32::try_from(findings.len()).unwrap_or(i32::MAX);
                self.progress(true)
            }
            StepOutcome::Failed {
                step,
                error,
                started_at,
                finished_at,
            } => self.mark_failed(*step, error, *started_at, *finished_at, now),
        }
    }

    fn record_synth(&mut self, outcome: &SynthesisOutcome, now: DateTime<Utc>) -> AuditProgress {
        match outcome {
            SynthesisOutcome::Succeeded {
                started_at,
                finished_at,
                ..
            } => {
                self.mark_completed(ReviewStep::Synthesizer, *started_at, *finished_at, now);
                self.progress(true)
            }
            SynthesisOutcome::Failed {
                error,
                started_at,
                finished_at,
            } => self.mark_failed(
                ReviewStep::Synthesizer,
                error,
                *started_at,
                *finished_at,
                now,
            ),
            SynthesisOutcome::Skipped { reason } => {
                self.mark_skipped(ReviewStep::Synthesizer, reason, now);
                self.progress(true)
            }
        }
    }

    fn progress(&self, update_memo: bool) -> AuditProgress {
        AuditProgress {
            audit_id: self.audit_id.clone(),
            runs: self.runs.clone(),
            update_memo,
        }
    }
}

#[derive(Default)]
struct ReviewStageResult {
    outcomes: Vec<StepOutcome>,
    planner_error: Option<String>,
    cancelled: bool,
}

#[derive(Default)]
struct SynthesisStageResult {
    summary_md: String,
    cancelled: bool,
}

/// Runs Stage 1 planning, specialist or general reviews, and Stage 2 synthesis.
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
            error_message: planner_error,
            any_failed: true,
            next_finding_id: input.next_finding_id.max(1),
            cancelled,
            ..Default::default()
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

    let mut assembled = build_findings(ctx, &stage.outcomes, input.next_finding_id, ops.now());
    let synth = if !cancelled && any_succeeded {
        run_synthesis_stage(ops, ctx, &tracker, &mut assembled.findings).await
    } else {
        SynthesisStageResult::default()
    };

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
        summary_md: synth.summary_md,
        error_message,
        any_succeeded,
        any_failed,
        next_finding_id: assembled.next_finding_id,
        cancelled: cancelled || synth.cancelled,
    }
}

async fn emit_progress<O: AuditOps>(
    ops: &O,
    tracker: &RefCell<PassRunTracker>,
    update: impl FnOnce(&mut PassRunTracker, DateTime<Utc>) -> AuditProgress,
) {
    let progress = update(&mut tracker.borrow_mut(), ops.now());
    ops.emit_progress(progress).await;
}

async fn run_synthesis_stage<O: AuditOps>(
    ops: &O,
    ctx: &ReviewActivityContext,
    tracker: &RefCell<PassRunTracker>,
    findings: &mut [ReviewFinding],
) -> SynthesisStageResult {
    if findings.is_empty() {
        emit_progress(ops, tracker, |t, now| {
            t.mark_skipped(ReviewStep::Synthesizer, "no findings to synthesize", now);
            t.progress(true)
        })
        .await;
        return SynthesisStageResult::default();
    }

    emit_progress(ops, tracker, |t, now| {
        t.mark_running(ReviewStep::Synthesizer, "Synthesizing findings", now)
    })
    .await;

    match ops
        .synthesize_findings(SynthesizeInput {
            ctx: ctx.clone(),
            findings: findings.to_vec(),
        })
        .await
    {
        Ok(out) => {
            let at = ops.now();
            let summary_md = match &out {
                SynthesisOutcome::Succeeded { output: synth, .. } => {
                    apply_synthesis_output(findings, synth, at);
                    synth.summary_md.clone()
                }
                _ => String::new(),
            };
            let progress = tracker.borrow_mut().record_synth(&out, at);
            ops.emit_progress(progress).await;
            SynthesisStageResult {
                summary_md,
                cancelled: false,
            }
        }
        Err(AuditOpError::Cancelled) => SynthesisStageResult {
            cancelled: true,
            ..Default::default()
        },
        Err(AuditOpError::Failed(error)) => {
            emit_progress(ops, tracker, |t, now| {
                t.mark_failed(ReviewStep::Synthesizer, &error, None, None, now)
            })
            .await;
            SynthesisStageResult::default()
        }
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

    emit_progress(ops, tracker, |t, now| {
        t.mark_running(ReviewStep::Planner, "Planning specialist graph", now)
    })
    .await;

    let plan = match ops.plan_review(PlanReviewInput { ctx: ctx.clone() }).await {
        Ok(plan) => plan,
        Err(AuditOpError::Cancelled) => {
            return ReviewStageResult {
                cancelled: true,
                ..Default::default()
            };
        }
        Err(AuditOpError::Failed(error)) => {
            emit_progress(ops, tracker, |t, now| {
                t.mark_failed(ReviewStep::Planner, &error, None, None, now)
            })
            .await;
            return ReviewStageResult {
                planner_error: Some(error),
                ..Default::default()
            };
        }
    };

    emit_progress(ops, tracker, |t, now| t.record_plan(&plan, now)).await;

    if plan.steps.is_empty() {
        return run_general_stage(ops, ctx, tracker).await;
    }

    let futs = plan.steps.iter().map(|sp| async {
        let step = sp.lens.to_step();
        emit_progress(ops, tracker, |t, now| t.mark_running(step, "Running", now)).await;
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
        emit_progress(ops, tracker, |t, now| t.record_step(&outcome, now)).await;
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
        cancelled: any_cancelled,
        ..Default::default()
    }
}

async fn run_general_stage<O: AuditOps>(
    ops: &O,
    ctx: &ReviewActivityContext,
    tracker: &RefCell<PassRunTracker>,
) -> ReviewStageResult {
    emit_progress(ops, tracker, |t, now| {
        t.mark_running(ReviewStep::General, "Running general review", now)
    })
    .await;
    let res = ops
        .review_general(GeneralReviewInput { ctx: ctx.clone() })
        .await;
    match unwrap_step_result(ReviewStep::General, res) {
        Some(outcome) => {
            emit_progress(ops, tracker, |t, now| t.record_step(&outcome, now)).await;
            ReviewStageResult {
                outcomes: vec![outcome],
                ..Default::default()
            }
        }
        None => ReviewStageResult {
            cancelled: true,
            ..Default::default()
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
        let StepOutcome::Succeeded {
            step,
            findings: raw,
            ..
        } = outcome
        else {
            continue;
        };
        let node_key = step.node_key();
        for vf in raw {
            let id = next_id;
            next_id += 1;
            findings.push(ReviewFinding {
                id,
                audit_id: ctx.audit_id.clone(),
                review_id: ctx.review_id.clone(),
                revision: ctx.revision,
                node_key: node_key.to_string(),
                found_by_nodes: vec![node_key.to_string()],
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
                ..Default::default()
            });
        }
    }
    AssembledFindings {
        findings,
        next_finding_id: next_id,
    }
}
