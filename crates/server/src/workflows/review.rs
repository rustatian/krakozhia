//! Single bounded deterministic `ReviewWorkflow` with typed activities and Temporal `#[query]`.

use std::collections::BTreeMap;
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
enum ReviewOpError {
    /// Workflow or activity was cancelled.
    Cancelled,
    /// Non-cancellation failure message.
    Failed(String),
}

/// Typed activity interface executed by `run_review_workflow`.
trait ReviewOps {
    /// Runs `codex_review` on `CODEX_QUEUE`.
    async fn codex_review(&self, input: CodexReviewInput) -> Result<StepOutcome, ReviewOpError>;
    /// Runs `plan_review` on `AGY_QUEUE`.
    async fn plan_review(&self, input: PlanReviewInput) -> Result<PlanOutcome, ReviewOpError>;
    /// Runs `review_general` on `AGY_QUEUE`.
    async fn review_general(&self, input: GeneralReviewInput)
    -> Result<StepOutcome, ReviewOpError>;
    /// Runs one typed specialist review activity on `AGY_QUEUE`.
    async fn review_specialist(
        &self,
        lens: SpecialistLens,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ReviewOpError>;
    /// Runs `synthesize_findings` on `AGY_QUEUE`.
    async fn synthesize_findings(
        &self,
        input: SynthesizeInput,
    ) -> Result<SynthesisOutcome, ReviewOpError>;
    /// Persists workflow results idempotently on `WORKFLOW_QUEUE`.
    async fn save_audit_result(
        &self,
        input: PersistAuditResultInput,
    ) -> Result<ReviewAuditStatus, ReviewOpError>;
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

/// Executes `ReviewWorkflow` orchestration deterministically.
async fn run_review_workflow<O: ReviewOps>(
    ops: &O,
    input: &ReviewWorkflowInput,
) -> Result<ReviewWorkflowOutput, ReviewOpError> {
    ops.update_progress(|snap| {
        snap.status = ReviewAuditStatus::Reviewing;
    });

    let persist = run_full_review(ops, input).await?;

    let status = ops.save_audit_result(persist).await?;
    ops.update_progress(|snap| {
        snap.status = status;
    });
    Ok(ReviewWorkflowOutput {
        audit_id: input.audit_id.clone(),
        status,
    })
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
            Some(run_synthesis_step(ops, input, step_outputs).await?)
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
            next_local_id: input.first_finding_id,
        })
        .await
    {
        Ok(out) => out,
        Err(ReviewOpError::Cancelled) => return Err(ReviewOpError::Cancelled),
        Err(ReviewOpError::Failed(error)) => SynthesisOutcome::Failed {
            error,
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
            let mut run = ReviewAuditRun::queued(0, audit_id, step, DateTime::UNIX_EPOCH);
            run.status = status;
            run.stage_message = stage.to_string();
            snap.runs.push(run);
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

/// Bounded Temporal workflow running one complete review audit.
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

    /// Runs the Review Graph audit and exits immediately after persistence.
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use krakozhia_protocol::temporal::PlannedSpecialist;

    use super::*;

    #[derive(Default)]
    struct FakeOps {
        calls: Mutex<Vec<String>>,
        saved: Mutex<Vec<PersistAuditResultInput>>,
        fail_specialist: bool,
        cancel_planner: bool,
        tiny_plan: bool,
    }

    impl FakeOps {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        fn last_saved(&self) -> PersistAuditResultInput {
            self.saved.lock().unwrap().last().unwrap().clone()
        }
    }

    impl ReviewOps for FakeOps {
        async fn codex_review(
            &self,
            _input: CodexReviewInput,
        ) -> Result<StepOutcome, ReviewOpError> {
            self.calls.lock().unwrap().push("codex".to_string());
            Ok(StepOutcome::Succeeded {
                step: ReviewStep::Codex,
                output_key: "audits/a/steps/codex.json".to_string(),
                finding_count: 1,
                session_id: "s-codex".to_string(),
                started_at: None,
                finished_at: None,
            })
        }

        async fn plan_review(&self, _input: PlanReviewInput) -> Result<PlanOutcome, ReviewOpError> {
            self.calls.lock().unwrap().push("planner".to_string());
            if self.cancel_planner {
                return Err(ReviewOpError::Cancelled);
            }
            let steps = if self.tiny_plan {
                Vec::new()
            } else {
                vec![
                    PlannedSpecialist {
                        lens: SpecialistLens::CorrectnessSecurity,
                        focus_bullets: Vec::new(),
                        target_bundles: Vec::new(),
                        assigned_skills: Vec::new(),
                    },
                    PlannedSpecialist {
                        lens: SpecialistLens::StandardsSimplification,
                        focus_bullets: Vec::new(),
                        target_bundles: Vec::new(),
                        assigned_skills: Vec::new(),
                    },
                ]
            };
            Ok(PlanOutcome {
                summary: "plan".to_string(),
                steps,
                ..Default::default()
            })
        }

        async fn review_general(
            &self,
            _input: GeneralReviewInput,
        ) -> Result<StepOutcome, ReviewOpError> {
            self.calls.lock().unwrap().push("general".to_string());
            Ok(StepOutcome::Succeeded {
                step: ReviewStep::General,
                output_key: "audits/a/steps/general.json".to_string(),
                finding_count: 1,
                session_id: "s-gen".to_string(),
                started_at: None,
                finished_at: None,
            })
        }

        async fn review_specialist(
            &self,
            lens: SpecialistLens,
            _input: SpecialistReviewInput,
        ) -> Result<StepOutcome, ReviewOpError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("specialist:{}", lens.as_str()));
            if self.fail_specialist && lens == SpecialistLens::StandardsSimplification {
                return Err(ReviewOpError::Failed("worker died".to_string()));
            }
            Ok(StepOutcome::Succeeded {
                step: lens.to_step(),
                output_key: format!("audits/a/steps/{}.json", lens.as_str()),
                finding_count: 1,
                session_id: String::new(),
                started_at: None,
                finished_at: None,
            })
        }

        async fn synthesize_findings(
            &self,
            input: SynthesizeInput,
        ) -> Result<SynthesisOutcome, ReviewOpError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("synth:{}", input.step_outputs.len()));
            Ok(SynthesisOutcome::Succeeded {
                output_key: "audits/a/synthesis/tok.json".to_string(),
                session_id: "s-synth".to_string(),
                started_at: None,
                finished_at: None,
            })
        }

        async fn save_audit_result(
            &self,
            input: PersistAuditResultInput,
        ) -> Result<ReviewAuditStatus, ReviewOpError> {
            self.calls.lock().unwrap().push("save".to_string());
            self.saved.lock().unwrap().push(input);
            Ok(ReviewAuditStatus::AwaitingTriage)
        }

        fn update_progress(&self, f: impl FnOnce(&mut AuditProgressSnapshot)) {
            let mut snap = AuditProgressSnapshot::default();
            f(&mut snap);
        }
    }

    fn base_input(scope: ReviewerScope, tiny_diff: bool) -> ReviewWorkflowInput {
        ReviewWorkflowInput {
            review_id: "rev_1".to_string(),
            audit_id: "aud_1".to_string(),
            revision: 1,
            mode: ReviewAuditMode::Full,
            base_revision: 0,
            reviewer_scope: scope,
            manifest_key: "audits/aud_1/manifest.json".to_string(),
            tiny_diff,
            first_finding_id: 1,
            node_sessions: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn full_specialist_fan_out_orders_steps_and_persists_partial_failure() {
        let ops = FakeOps {
            fail_specialist: true,
            ..Default::default()
        };
        let out = run_review_workflow(&ops, &base_input(ReviewerScope::Both, false))
            .await
            .unwrap();
        assert_eq!(out.status, ReviewAuditStatus::AwaitingTriage);

        let saved = ops.last_saved();
        assert_eq!(saved.steps.len(), 3);
        assert!(matches!(
            saved.steps[0],
            StepOutcome::Succeeded {
                step: ReviewStep::Codex,
                ..
            }
        ));
        assert!(matches!(
            saved.steps[1],
            StepOutcome::Succeeded {
                step: ReviewStep::CorrectnessSecurity,
                ..
            }
        ));
        assert!(matches!(
            saved.steps[2],
            StepOutcome::Failed {
                step: ReviewStep::StandardsSimplification,
                ..
            }
        ));
        assert!(matches!(
            saved.synthesis,
            Some(SynthesisOutcome::Succeeded { .. })
        ));
        assert!(ops.calls().contains(&"synth:2".to_string()));
    }

    #[tokio::test]
    async fn tiny_diff_skips_planner_and_codex_only_skips_synthesizer() {
        let tiny_ops = FakeOps::default();
        run_review_workflow(&tiny_ops, &base_input(ReviewerScope::Both, true))
            .await
            .unwrap();
        let tiny_calls = tiny_ops.calls();
        assert!(tiny_calls.contains(&"general".to_string()));
        assert!(!tiny_calls.contains(&"planner".to_string()));
        assert!(tiny_calls.contains(&"synth:2".to_string()));

        let codex_ops = FakeOps::default();
        run_review_workflow(&codex_ops, &base_input(ReviewerScope::CodexOnly, false))
            .await
            .unwrap();
        let codex_calls = codex_ops.calls();
        assert_eq!(codex_calls, vec!["codex", "save"]);
    }

    #[tokio::test]
    async fn cancellation_returns_cancelled_error() {
        let cancel_ops = FakeOps {
            cancel_planner: true,
            ..Default::default()
        };
        let err = run_review_workflow(&cancel_ops, &base_input(ReviewerScope::AgyOnly, false))
            .await
            .unwrap_err();
        assert_eq!(err, ReviewOpError::Cancelled);
    }
}
