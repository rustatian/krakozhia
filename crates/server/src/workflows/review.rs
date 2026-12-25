//! Single bounded deterministic `ReviewWorkflow` with typed activities and Temporal `#[query]`.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use chrono::DateTime;
use futures::future::join_all;
use krakozhia_protocol::audit::{
    ReviewAuditMode, ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus, ReviewStep,
    ReviewerScope, SpecialistLens,
};
use krakozhia_protocol::temporal::{
    AGY_QUEUE, AuditProgressSnapshot, CODEX_QUEUE, CodexReviewInput, ERR_TYPE_AUTH_EXPIRED,
    ERR_TYPE_INVALID_INPUT, GeneralReviewInput, PlanOutcome, PlanReviewInput,
    SpecialistReviewInput, StepOutcome, StepOutputRef, SynthesisOutcome, SynthesizeInput,
};
use serde::{Deserialize, Serialize};
use temporalio_common::RetryPolicy;
use temporalio_macros::{workflow, workflow_methods};
use temporalio_sdk::{
    ActivityExecutionError, ActivityOptions, ApplicationFailure, WorkflowContext,
    WorkflowContextView, WorkflowResult, WorkflowTermination,
};

use super::activities::{
    PersistAuditResultInput, RemoteAgyActivities, RemoteCodexActivities, ServerActivities,
};

const SERVER_ACTIVITY_TIMEOUT: Duration = Duration::from_secs(90);
const REVIEWER_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(60);
const REVIEWER_START_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const PLANNER_SYNTH_START_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Single-step retry parameters passed inside `ReviewWorkflowInput::only_step`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryStepSpec {
    /// Step to execute again.
    pub step: ReviewStep,
    /// Persisted planner focus bullets for specialist retries.
    #[serde(default)]
    pub focus_bullets: Vec<String>,
    /// Persisted diff bundle IDs for specialist retries.
    #[serde(default)]
    pub target_bundles: Vec<String>,
    /// Persisted assigned skill names for specialist retries.
    #[serde(default)]
    pub assigned_skills: Vec<String>,
    /// RustFS key pointing to preserved existing findings for re-synthesis.
    #[serde(default)]
    pub existing_findings_key: Option<String>,
    /// Prior CLI session ID to resume, if any.
    #[serde(default)]
    pub prior_session_id: String,
}

/// Input payload for `ReviewWorkflow`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewWorkflowInput {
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
    /// Enabled reviewer scope persisted on the audit.
    #[serde(default)]
    pub reviewer_scope: ReviewerScope,
    /// RustFS key pointing to `AuditManifest`.
    pub manifest_key: String,
    /// True when Stage 0 selected the tiny-diff fast path.
    #[serde(default)]
    pub tiny_diff: bool,
    /// First finding ID assigned by synthesis for newly emitted findings.
    pub first_finding_id: i64,
    /// Prior CLI session IDs keyed by `node_key`.
    #[serde(default)]
    pub node_sessions: BTreeMap<String, String>,
    /// When `Some`, runs only this retry step (plus optional re-synthesis).
    #[serde(default)]
    pub only_step: Option<RetryStepSpec>,
}

/// Output returned when `ReviewWorkflow` completes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewWorkflowOutput {
    /// Audit identifier.
    pub audit_id: String,
    /// Resulting persisted audit status.
    pub status: ReviewAuditStatus,
}

/// Error returned by one `ReviewOps` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewOpError {
    /// Workflow or activity was cancelled.
    Cancelled,
    /// Non-cancellation failure message.
    Failed(String),
}

/// Typed activity interface executed by `run_review_workflow`.
pub trait ReviewOps {
    /// Runs `codex_review` on `CODEX_QUEUE`.
    fn codex_review(
        &self,
        input: CodexReviewInput,
    ) -> impl Future<Output = Result<StepOutcome, ReviewOpError>>;
    /// Runs `plan_review` on `AGY_QUEUE`.
    fn plan_review(
        &self,
        input: PlanReviewInput,
    ) -> impl Future<Output = Result<PlanOutcome, ReviewOpError>>;
    /// Runs `review_general` on `AGY_QUEUE`.
    fn review_general(
        &self,
        input: GeneralReviewInput,
    ) -> impl Future<Output = Result<StepOutcome, ReviewOpError>>;
    /// Runs one typed specialist review activity on `AGY_QUEUE`.
    fn review_specialist(
        &self,
        lens: SpecialistLens,
        input: SpecialistReviewInput,
    ) -> impl Future<Output = Result<StepOutcome, ReviewOpError>>;
    /// Runs `synthesize_findings` on `AGY_QUEUE`.
    fn synthesize_findings(
        &self,
        input: SynthesizeInput,
    ) -> impl Future<Output = Result<SynthesisOutcome, ReviewOpError>>;
    /// Persists workflow results idempotently on `WORKFLOW_QUEUE`.
    fn save_audit_result(
        &self,
        input: PersistAuditResultInput,
    ) -> impl Future<Output = Result<ReviewAuditStatus, ReviewOpError>>;
    /// Updates deterministic workflow memory exposed via `#[query] get_progress`.
    fn update_progress(&self, f: impl FnOnce(&mut AuditProgressSnapshot));
}

/// Live Temporal implementation of `ReviewOps`.
struct TemporalReviewOps<'a, W> {
    ctx: &'a WorkflowContext<W>,
}

impl<'a, W> TemporalReviewOps<'a, W> {
    fn new(ctx: &'a WorkflowContext<W>) -> Self {
        Self { ctx }
    }

    fn map_err(&self, err: ActivityExecutionError) -> ReviewOpError {
        if self.ctx.cancellation_token().is_cancelled() || err.as_cancelled().is_some() {
            ReviewOpError::Cancelled
        } else {
            ReviewOpError::Failed(err.to_string())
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

impl ReviewOps for TemporalReviewOps<'_, ReviewWorkflow> {
    async fn codex_review(&self, input: CodexReviewInput) -> Result<StepOutcome, ReviewOpError> {
        self.ctx
            .execute_activity(
                RemoteCodexActivities::codex_review,
                input,
                reviewer_activity_options(CODEX_QUEUE),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn plan_review(&self, input: PlanReviewInput) -> Result<PlanOutcome, ReviewOpError> {
        self.ctx
            .execute_activity(
                RemoteAgyActivities::plan_review,
                input,
                planner_or_synth_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn review_general(
        &self,
        input: GeneralReviewInput,
    ) -> Result<StepOutcome, ReviewOpError> {
        self.ctx
            .execute_activity(
                RemoteAgyActivities::review_general,
                input,
                reviewer_activity_options(AGY_QUEUE),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn review_specialist(
        &self,
        lens: SpecialistLens,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ReviewOpError> {
        let opts = reviewer_activity_options(AGY_QUEUE);
        let res = match lens {
            SpecialistLens::CorrectnessSecurity => {
                self.ctx
                    .execute_activity(
                        RemoteAgyActivities::review_correctness_security,
                        input,
                        opts,
                    )
                    .await
            }
            SpecialistLens::StandardsSimplification => {
                self.ctx
                    .execute_activity(
                        RemoteAgyActivities::review_standards_simplification,
                        input,
                        opts,
                    )
                    .await
            }
            SpecialistLens::TestsVerification => {
                self.ctx
                    .execute_activity(RemoteAgyActivities::review_tests_verification, input, opts)
                    .await
            }
            SpecialistLens::PerformanceSystems => {
                self.ctx
                    .execute_activity(RemoteAgyActivities::review_performance_systems, input, opts)
                    .await
            }
            SpecialistLens::InfraOps => {
                self.ctx
                    .execute_activity(RemoteAgyActivities::review_infra_ops, input, opts)
                    .await
            }
        };
        res.map_err(|err| self.map_err(err))
    }

    async fn synthesize_findings(
        &self,
        input: SynthesizeInput,
    ) -> Result<SynthesisOutcome, ReviewOpError> {
        self.ctx
            .execute_activity(
                RemoteAgyActivities::synthesize_findings,
                input,
                planner_or_synth_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn save_audit_result(
        &self,
        input: PersistAuditResultInput,
    ) -> Result<ReviewAuditStatus, ReviewOpError> {
        self.ctx
            .execute_activity(
                ServerActivities::save_audit_result,
                input,
                server_activity_options(),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    fn update_progress(&self, f: impl FnOnce(&mut AuditProgressSnapshot)) {
        self.ctx.state_mut(|s| f(&mut s.progress));
    }
}

/// Executes full or single-step retry `ReviewWorkflow` orchestration deterministically.
pub async fn run_review_workflow<O: ReviewOps>(
    ops: &O,
    input: &ReviewWorkflowInput,
) -> Result<ReviewWorkflowOutput, ReviewOpError> {
    ops.update_progress(|snap| {
        snap.status = ReviewAuditStatus::Reviewing;
    });

    let persist = match &input.only_step {
        Some(retry) => run_single_step_retry(ops, input, retry).await?,
        None => run_full_review(ops, input).await?,
    };

    let status = ops.save_audit_result(persist).await?;
    ops.update_progress(|snap| {
        snap.status = status;
    });
    Ok(ReviewWorkflowOutput {
        audit_id: input.audit_id.clone(),
        status,
    })
}

async fn run_single_step_retry<O: ReviewOps>(
    ops: &O,
    input: &ReviewWorkflowInput,
    retry: &RetryStepSpec,
) -> Result<PersistAuditResultInput, ReviewOpError> {
    if retry.step == ReviewStep::Planner {
        return Err(ReviewOpError::Failed(
            "planner step cannot be retried".to_string(),
        ));
    }

    if retry.step == ReviewStep::Synthesizer {
        let synth =
            run_synthesis_step(ops, input, Vec::new(), retry.existing_findings_key.clone()).await?;
        return Ok(PersistAuditResultInput {
            review_id: input.review_id.clone(),
            audit_id: input.audit_id.clone(),
            plan: None,
            steps: Vec::new(),
            synthesis: Some(synth),
            terminal_error: None,
            is_single_step_retry: true,
            first_finding_id: input.first_finding_id,
        });
    }

    let step_outcome = run_retry_producer(ops, input, retry).await?;
    let mut step_outputs = Vec::new();
    let should_synthesize = match &step_outcome {
        StepOutcome::Succeeded {
            step,
            output_key,
            finding_count,
            ..
        } => {
            if *finding_count > 0 {
                step_outputs.push(StepOutputRef {
                    step: *step,
                    output_key: output_key.clone(),
                    finding_count: *finding_count,
                });
            }
            input.reviewer_scope.includes_agy()
                && (*finding_count > 0 || retry.existing_findings_key.is_some())
        }
        StepOutcome::Failed { .. } => false,
    };

    let synthesis = if should_synthesize {
        Some(
            run_synthesis_step(
                ops,
                input,
                step_outputs,
                retry.existing_findings_key.clone(),
            )
            .await?,
        )
    } else {
        None
    };

    Ok(PersistAuditResultInput {
        review_id: input.review_id.clone(),
        audit_id: input.audit_id.clone(),
        plan: None,
        steps: vec![step_outcome],
        synthesis,
        terminal_error: None,
        is_single_step_retry: true,
        first_finding_id: input.first_finding_id,
    })
}

async fn run_retry_producer<O: ReviewOps>(
    ops: &O,
    input: &ReviewWorkflowInput,
    retry: &RetryStepSpec,
) -> Result<StepOutcome, ReviewOpError> {
    let step = retry.step;
    set_step_progress(
        ops,
        &input.audit_id,
        step,
        ReviewAuditRunStatus::Running,
        "Running",
    );
    let res = match step {
        ReviewStep::Codex => {
            ops.codex_review(CodexReviewInput {
                review_id: input.review_id.clone(),
                audit_id: input.audit_id.clone(),
                revision: input.revision,
                mode: input.mode,
                base_revision: input.base_revision,
                manifest_key: input.manifest_key.clone(),
                prior_session_id: retry.prior_session_id.clone(),
            })
            .await
        }
        ReviewStep::General => {
            ops.review_general(GeneralReviewInput {
                review_id: input.review_id.clone(),
                audit_id: input.audit_id.clone(),
                revision: input.revision,
                mode: input.mode,
                base_revision: input.base_revision,
                manifest_key: input.manifest_key.clone(),
                prior_session_id: retry.prior_session_id.clone(),
            })
            .await
        }
        other => {
            let Some(lens) = other.lens() else {
                return Err(ReviewOpError::Failed(format!(
                    "step \"{}\" is not a finding producer",
                    other.node_key()
                )));
            };
            ops.review_specialist(
                lens,
                SpecialistReviewInput {
                    review_id: input.review_id.clone(),
                    audit_id: input.audit_id.clone(),
                    revision: input.revision,
                    mode: input.mode,
                    base_revision: input.base_revision,
                    manifest_key: input.manifest_key.clone(),
                    focus_bullets: retry.focus_bullets.clone(),
                    target_bundles: retry.target_bundles.clone(),
                    assigned_skills: retry.assigned_skills.clone(),
                    prior_session_id: retry.prior_session_id.clone(),
                },
            )
            .await
        }
    };
    let outcome = unwrap_step_result(step, res)?;
    record_step_progress(ops, &input.audit_id, &outcome);
    Ok(outcome)
}

async fn run_full_review<O: ReviewOps>(
    ops: &O,
    input: &ReviewWorkflowInput,
) -> Result<PersistAuditResultInput, ReviewOpError> {
    let scope = input.reviewer_scope;

    let codex_fut = async {
        if !scope.includes_codex() {
            return Ok::<Option<StepOutcome>, ReviewOpError>(None);
        }
        set_step_progress(
            ops,
            &input.audit_id,
            ReviewStep::Codex,
            ReviewAuditRunStatus::Running,
            "Running Codex review",
        );
        let prior = prior_session(input, ReviewStep::Codex);
        let res = ops
            .codex_review(CodexReviewInput {
                review_id: input.review_id.clone(),
                audit_id: input.audit_id.clone(),
                revision: input.revision,
                mode: input.mode,
                base_revision: input.base_revision,
                manifest_key: input.manifest_key.clone(),
                prior_session_id: prior,
            })
            .await;
        let outcome = unwrap_step_result(ReviewStep::Codex, res)?;
        record_step_progress(ops, &input.audit_id, &outcome);
        Ok(Some(outcome))
    };

    let agy_fut = async {
        if !scope.includes_agy() {
            return Ok::<(Option<PlanOutcome>, Vec<StepOutcome>), ReviewOpError>((
                None,
                Vec::new(),
            ));
        }
        if input.tiny_diff {
            let prior = prior_session(input, ReviewStep::General);
            let outcome = run_general_step(ops, input, prior).await?;
            return Ok((None, vec![outcome]));
        }

        set_step_progress(
            ops,
            &input.audit_id,
            ReviewStep::Planner,
            ReviewAuditRunStatus::Running,
            "Planning specialist graph",
        );
        let plan = ops
            .plan_review(PlanReviewInput {
                review_id: input.review_id.clone(),
                audit_id: input.audit_id.clone(),
                revision: input.revision,
                mode: input.mode,
                base_revision: input.base_revision,
                manifest_key: input.manifest_key.clone(),
            })
            .await?;
        set_step_progress(
            ops,
            &input.audit_id,
            ReviewStep::Planner,
            ReviewAuditRunStatus::Completed,
            if plan.used_fallback {
                "Fallback plan"
            } else {
                "Completed"
            },
        );

        if plan.steps.is_empty() {
            let prior = prior_session(input, ReviewStep::General);
            let outcome = run_general_step(ops, input, prior).await?;
            return Ok((Some(plan), vec![outcome]));
        }

        let spec_futs = plan.steps.iter().map(|spec| async {
            let step = spec.lens.to_step();
            set_step_progress(
                ops,
                &input.audit_id,
                step,
                ReviewAuditRunStatus::Running,
                "Running",
            );
            let prior = prior_session(input, step);
            let res = ops
                .review_specialist(
                    spec.lens,
                    SpecialistReviewInput {
                        review_id: input.review_id.clone(),
                        audit_id: input.audit_id.clone(),
                        revision: input.revision,
                        mode: input.mode,
                        base_revision: input.base_revision,
                        manifest_key: input.manifest_key.clone(),
                        focus_bullets: spec.focus_bullets.clone(),
                        target_bundles: spec.target_bundles.clone(),
                        assigned_skills: spec.assigned_skills.clone(),
                        prior_session_id: prior,
                    },
                )
                .await;
            let outcome = unwrap_step_result(step, res)?;
            record_step_progress(ops, &input.audit_id, &outcome);
            Ok::<StepOutcome, ReviewOpError>(outcome)
        });
        let joined = join_all(spec_futs).await;
        let mut outcomes = Vec::with_capacity(joined.len());
        for res in joined {
            outcomes.push(res?);
        }
        Ok((Some(plan), outcomes))
    };

    let (codex_res, agy_res) = futures::join!(codex_fut, agy_fut);
    let codex_outcome = codex_res?;
    let (plan, agy_outcomes) = agy_res?;

    // Order collected outcomes deterministically: Codex first, then Agy in plan order.
    let mut steps = Vec::with_capacity(agy_outcomes.len() + usize::from(codex_outcome.is_some()));
    if let Some(codex) = codex_outcome {
        steps.push(codex);
    }
    steps.extend(agy_outcomes);

    let step_outputs: Vec<StepOutputRef> = steps
        .iter()
        .filter_map(|outcome| match outcome {
            StepOutcome::Succeeded {
                step,
                output_key,
                finding_count,
                ..
            } if *finding_count > 0 => Some(StepOutputRef {
                step: *step,
                output_key: output_key.clone(),
                finding_count: *finding_count,
            }),
            _ => None,
        })
        .collect();

    let synthesis = if scope.includes_agy() {
        if step_outputs.is_empty() {
            let skipped = SynthesisOutcome::Skipped {
                reason: "no findings to synthesize".to_string(),
            };
            record_synth_progress(ops, &input.audit_id, &skipped);
            Some(skipped)
        } else {
            Some(run_synthesis_step(ops, input, step_outputs, None).await?)
        }
    } else {
        None
    };

    Ok(PersistAuditResultInput {
        review_id: input.review_id.clone(),
        audit_id: input.audit_id.clone(),
        plan,
        steps,
        synthesis,
        terminal_error: None,
        is_single_step_retry: false,
        first_finding_id: input.first_finding_id,
    })
}

async fn run_general_step<O: ReviewOps>(
    ops: &O,
    input: &ReviewWorkflowInput,
    prior_session_id: String,
) -> Result<StepOutcome, ReviewOpError> {
    set_step_progress(
        ops,
        &input.audit_id,
        ReviewStep::General,
        ReviewAuditRunStatus::Running,
        "Running Agy general review",
    );
    let res = ops
        .review_general(GeneralReviewInput {
            review_id: input.review_id.clone(),
            audit_id: input.audit_id.clone(),
            revision: input.revision,
            mode: input.mode,
            base_revision: input.base_revision,
            manifest_key: input.manifest_key.clone(),
            prior_session_id,
        })
        .await;
    let outcome = unwrap_step_result(ReviewStep::General, res)?;
    record_step_progress(ops, &input.audit_id, &outcome);
    Ok(outcome)
}

async fn run_synthesis_step<O: ReviewOps>(
    ops: &O,
    input: &ReviewWorkflowInput,
    step_outputs: Vec<StepOutputRef>,
    existing_findings_key: Option<String>,
) -> Result<SynthesisOutcome, ReviewOpError> {
    set_step_progress(
        ops,
        &input.audit_id,
        ReviewStep::Synthesizer,
        ReviewAuditRunStatus::Running,
        "Synthesizing findings",
    );
    let synth = match ops
        .synthesize_findings(SynthesizeInput {
            review_id: input.review_id.clone(),
            audit_id: input.audit_id.clone(),
            revision: input.revision,
            mode: input.mode,
            base_revision: input.base_revision,
            manifest_key: input.manifest_key.clone(),
            step_outputs,
            existing_findings_key,
            next_local_id: input.first_finding_id,
        })
        .await
    {
        Ok(out) => out,
        Err(ReviewOpError::Cancelled) => return Err(ReviewOpError::Cancelled),
        Err(ReviewOpError::Failed(error)) => SynthesisOutcome::Failed {
            error,
            prompt_key: String::new(),
            session_id: String::new(),
            started_at: None,
            finished_at: None,
        },
    };
    record_synth_progress(ops, &input.audit_id, &synth);
    Ok(synth)
}

fn unwrap_step_result(
    step: ReviewStep,
    res: Result<StepOutcome, ReviewOpError>,
) -> Result<StepOutcome, ReviewOpError> {
    match res {
        Ok(outcome) => Ok(outcome),
        Err(ReviewOpError::Cancelled) => Err(ReviewOpError::Cancelled),
        Err(ReviewOpError::Failed(error)) => Ok(StepOutcome::Failed {
            step,
            error,
            prompt_key: String::new(),
            session_id: String::new(),
            started_at: None,
            finished_at: None,
        }),
    }
}

fn prior_session(input: &ReviewWorkflowInput, step: ReviewStep) -> String {
    input
        .node_sessions
        .get(step.node_key())
        .cloned()
        .unwrap_or_default()
}

fn set_step_progress<O: ReviewOps>(
    ops: &O,
    audit_id: &str,
    step: ReviewStep,
    status: ReviewAuditRunStatus,
    stage: &str,
) {
    let key = step.node_key();
    ops.update_progress(|snap| {
        if let Some(run) = snap.runs.iter_mut().find(|r| r.node_key == key) {
            run.status = status;
            run.stage_message = stage.to_string();
        } else {
            snap.runs.push(ReviewAuditRun {
                id: 0,
                audit_id: audit_id.to_string(),
                reviewer: step.reviewer().to_string(),
                node_key: key.to_string(),
                node_kind: step.node_kind(),
                label: step.label().to_string(),
                model: step.model().to_string(),
                reasoning_effort: step.reasoning_effort().to_string(),
                focus_md: String::new(),
                target_bundles: Vec::new(),
                assigned_skills: Vec::new(),
                raw_finding_count: 0,
                skip_reason: String::new(),
                status,
                stage_message: stage.to_string(),
                session_id: String::new(),
                summary_md: String::new(),
                error_message: String::new(),
                has_prompt: false,
                started_at: None,
                finished_at: None,
                updated_at: DateTime::UNIX_EPOCH,
            });
        }
    });
}

fn record_step_progress<O: ReviewOps>(ops: &O, audit_id: &str, outcome: &StepOutcome) {
    match outcome {
        StepOutcome::Succeeded { step, .. } => {
            set_step_progress(
                ops,
                audit_id,
                *step,
                ReviewAuditRunStatus::Completed,
                "Completed",
            );
        }
        StepOutcome::Failed { step, .. } => {
            set_step_progress(ops, audit_id, *step, ReviewAuditRunStatus::Failed, "Failed");
        }
    }
}

fn record_synth_progress<O: ReviewOps>(ops: &O, audit_id: &str, outcome: &SynthesisOutcome) {
    match outcome {
        SynthesisOutcome::Succeeded { .. } => {
            set_step_progress(
                ops,
                audit_id,
                ReviewStep::Synthesizer,
                ReviewAuditRunStatus::Completed,
                "Completed",
            );
        }
        SynthesisOutcome::Failed { .. } => {
            set_step_progress(
                ops,
                audit_id,
                ReviewStep::Synthesizer,
                ReviewAuditRunStatus::Failed,
                "Failed",
            );
        }
        SynthesisOutcome::Skipped { .. } => {
            set_step_progress(
                ops,
                audit_id,
                ReviewStep::Synthesizer,
                ReviewAuditRunStatus::Skipped,
                "Skipped",
            );
        }
    }
}

fn op_err_to_termination(err: ReviewOpError) -> WorkflowTermination {
    match err {
        ReviewOpError::Cancelled => WorkflowTermination::cancelled(),
        ReviewOpError::Failed(msg) => WorkflowTermination::from(
            ApplicationFailure::builder(std::io::Error::other(msg)).build(),
        ),
    }
}

/// Bounded Temporal workflow running one complete review audit or single-step retry.
#[workflow]
#[derive(Default)]
pub struct ReviewWorkflow {
    progress: AuditProgressSnapshot,
}

#[workflow_methods]
impl ReviewWorkflow {
    /// Returns the deterministic in-memory progress snapshot for live queries.
    #[query]
    pub fn get_progress(&self, _ctx: &WorkflowContextView) -> AuditProgressSnapshot {
        self.progress.clone()
    }

    /// Runs the Review Graph audit or single-step retry and exits immediately after persistence.
    #[run]
    pub async fn run(
        ctx: &mut WorkflowContext<Self>,
        input: ReviewWorkflowInput,
    ) -> WorkflowResult<ReviewWorkflowOutput> {
        let ops = TemporalReviewOps::new(ctx);
        run_review_workflow(&ops, &input)
            .await
            .map_err(op_err_to_termination)
    }
}
