//! Server persistence activity and typed remote activity declarations for `agy` and `codex`.

use std::sync::Arc;

use futures::stream::{self, StreamExt as _, TryStreamExt as _};
use krakozhia_artifacts::{ArtifactKey, ArtifactStore};
use krakozhia_protocol::audit::{ReviewAuditStatus, SynthesizerOutput};
use krakozhia_protocol::temporal::{
    ACTIVITY_CODEX_REVIEW, ACTIVITY_PLAN_REVIEW, ACTIVITY_REVIEW_CORRECTNESS_SECURITY,
    ACTIVITY_REVIEW_GENERAL, ACTIVITY_REVIEW_INFRA_OPS, ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS,
    ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION, ACTIVITY_REVIEW_TESTS_VERIFICATION,
    ACTIVITY_SAVE_AUDIT_RESULT, ACTIVITY_SYNTHESIZE_FINDINGS, CodexReviewInput,
    ERR_TYPE_INVALID_INPUT, GeneralReviewInput, PlanOutcome, PlanReviewInput,
    SpecialistReviewInput, StepFindingsOutput, StepOutcome, SynthesisOutcome, SynthesizeInput,
};
use krakozhia_store::{
    SaveAuditResultInput, SavePlanResult, SaveStepResult, SaveSynthesisResult, StepFindingRecord,
    Store, StoreError,
};
use serde::{Deserialize, Serialize};
use temporalio_macros::{activities, activity_definitions};
use temporalio_sdk::ApplicationFailure;
use temporalio_sdk::activities::{ActivityContext, ActivityError};

use crate::events::{AuditEventPublisher, AuditPublisher as _};

const MAX_CONCURRENT_STEP_READS: usize = 8;

/// Wire input sent by `ReviewWorkflow` to the server's single `save_audit_result` activity.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistAuditResultInput {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Planner outcome when `plan_review` executed.
    #[serde(default)]
    pub plan: Option<PlanOutcome>,
    /// Finding-producing step outcomes in deterministic synthesis order.
    #[serde(default)]
    pub steps: Vec<StepOutcome>,
    /// Synthesizer outcome when synthesis ran or was skipped.
    #[serde(default)]
    pub synthesis: Option<SynthesisOutcome>,
    /// Optional terminal workflow failure message.
    #[serde(default)]
    pub terminal_error: Option<String>,
    /// True when this workflow execution retried one step.
    #[serde(default)]
    pub is_single_step_retry: bool,
    /// Starting finding ID used by `synthesize_findings` for new findings in `steps`.
    pub first_finding_id: i64,
}

/// Server-hosted Temporal activities registered on `WORKFLOW_QUEUE`.
pub struct ServerActivities {
    store: Store,
    artifacts: ArtifactStore,
    publisher: AuditEventPublisher,
}

impl ServerActivities {
    /// Creates a server activity handler backed by PostgreSQL, RustFS, and SSE publishing.
    pub fn new(store: Store, artifacts: ArtifactStore, publisher: AuditEventPublisher) -> Self {
        Self {
            store,
            artifacts,
            publisher,
        }
    }
}

#[activities]
impl ServerActivities {
    /// Loads RustFS step and synthesis blobs, persists the audit idempotently, and emits SSE.
    #[activity(name = ACTIVITY_SAVE_AUDIT_RESULT)]
    pub async fn save_audit_result(
        self: Arc<Self>,
        _ctx: ActivityContext,
        input: PersistAuditResultInput,
    ) -> Result<ReviewAuditStatus, ActivityError> {
        let store_steps = stream::iter(input.steps)
            .map(|outcome| {
                let artifacts = self.artifacts.clone();
                async move { load_step_result(&artifacts, outcome).await }
            })
            .buffered(MAX_CONCURRENT_STEP_READS)
            .try_collect::<Vec<_>>()
            .await?;

        let synthesis = match input.synthesis {
            Some(synth) => Some(load_synthesis_result(&self.artifacts, synth).await?),
            None => None,
        };

        let plan = input.plan.map(|p| SavePlanResult {
            used_fallback: p.used_fallback,
            summary: p.summary,
            error_message: p.error_message,
            planned: p.steps,
            skipped: p.skipped,
            prompt_key: p.prompt_key,
            session_id: p.session_id,
            started_at: p.started_at,
            finished_at: p.finished_at,
        });

        let payload = SaveAuditResultInput {
            review_id: input.review_id,
            audit_id: input.audit_id,
            plan,
            steps: store_steps,
            synthesis,
            terminal_error: input.terminal_error,
            is_single_step_retry: input.is_single_step_retry,
            first_finding_id: input.first_finding_id,
        };

        let res = self
            .store
            .save_audit_result(&payload)
            .await
            .map_err(map_store_error)?;
        let status = res.detail.audit.status;
        if res.changed {
            self.publisher.publish_finalized_audit(res.detail).await;
        }
        Ok(status)
    }
}

async fn load_step_result(
    artifacts: &ArtifactStore,
    outcome: StepOutcome,
) -> Result<SaveStepResult, ActivityError> {
    match outcome {
        StepOutcome::Succeeded {
            step,
            output_key,
            prompt_key,
            session_id,
            started_at,
            finished_at,
            ..
        } => {
            let key =
                ArtifactKey::parse(&output_key).map_err(|err| invalid_input(err.to_string()))?;
            let blob: StepFindingsOutput = artifacts.get_json(&key).await.map_err(|err| {
                ActivityError::from(std::io::Error::other(format!(
                    "load step output {key}: {err}"
                )))
            })?;
            let findings = blob
                .findings
                .into_iter()
                .map(|finding| StepFindingRecord { step, finding })
                .collect();
            Ok(SaveStepResult {
                step,
                succeeded: true,
                error_message: String::new(),
                findings,
                prompt_key,
                session_id,
                started_at,
                finished_at,
            })
        }
        StepOutcome::Failed {
            step,
            error,
            prompt_key,
            session_id,
            started_at,
            finished_at,
        } => Ok(SaveStepResult {
            step,
            succeeded: false,
            error_message: error,
            findings: Vec::new(),
            prompt_key,
            session_id,
            started_at,
            finished_at,
        }),
    }
}

async fn load_synthesis_result(
    artifacts: &ArtifactStore,
    outcome: SynthesisOutcome,
) -> Result<SaveSynthesisResult, ActivityError> {
    match outcome {
        SynthesisOutcome::Succeeded {
            output_key,
            prompt_key,
            session_id,
            started_at,
            finished_at,
        } => {
            let key =
                ArtifactKey::parse(&output_key).map_err(|err| invalid_input(err.to_string()))?;
            let output: SynthesizerOutput = artifacts.get_json(&key).await.map_err(|err| {
                ActivityError::from(std::io::Error::other(format!(
                    "load synthesis output {key}: {err}"
                )))
            })?;
            Ok(SaveSynthesisResult {
                output: Some(output),
                skipped_reason: None,
                error_message: String::new(),
                prompt_key,
                session_id,
                started_at,
                finished_at,
            })
        }
        SynthesisOutcome::Failed {
            error,
            prompt_key,
            session_id,
            started_at,
            finished_at,
        } => Ok(SaveSynthesisResult {
            output: None,
            skipped_reason: None,
            error_message: error,
            prompt_key,
            session_id,
            started_at,
            finished_at,
        }),
        SynthesisOutcome::Skipped { reason } => Ok(SaveSynthesisResult {
            output: None,
            skipped_reason: Some(reason),
            error_message: String::new(),
            prompt_key: String::new(),
            session_id: String::new(),
            started_at: None,
            finished_at: None,
        }),
    }
}

fn map_store_error(err: StoreError) -> ActivityError {
    match err {
        StoreError::InvalidArgument(msg) => invalid_input(msg),
        other => ActivityError::from(other),
    }
}

fn invalid_input(message: String) -> ActivityError {
    ActivityError::application(
        ApplicationFailure::builder(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            message,
        ))
        .type_name(ERR_TYPE_INVALID_INPUT.to_string())
        .non_retryable(true)
        .build(),
    )
}

/// Declarations for remote Codex activities hosted on `CODEX_QUEUE`.
pub struct RemoteCodexActivities;

#[activity_definitions]
impl RemoteCodexActivities {
    /// Executes a full independent review on `CODEX_QUEUE`.
    #[activity(name = ACTIVITY_CODEX_REVIEW)]
    pub fn codex_review(_input: CodexReviewInput) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }
}

/// Declarations for remote Agy activities hosted on `AGY_QUEUE`.
pub struct RemoteAgyActivities;

#[activity_definitions]
impl RemoteAgyActivities {
    /// Runs the Stage 1 specialist planner on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_PLAN_REVIEW)]
    pub fn plan_review(_input: PlanReviewInput) -> Result<PlanOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the tiny-diff general reviewer on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_GENERAL)]
    pub fn review_general(_input: GeneralReviewInput) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the correctness and security specialist on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_CORRECTNESS_SECURITY)]
    pub fn review_correctness_security(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the standards and simplification specialist on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_STANDARDS_SIMPLIFICATION)]
    pub fn review_standards_simplification(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the tests and verification specialist on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_TESTS_VERIFICATION)]
    pub fn review_tests_verification(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the performance and systems specialist on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_PERFORMANCE_SYSTEMS)]
    pub fn review_performance_systems(
        _input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the infrastructure and operations specialist on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_REVIEW_INFRA_OPS)]
    pub fn review_infra_ops(_input: SpecialistReviewInput) -> Result<StepOutcome, ActivityError> {
        unimplemented!()
    }

    /// Runs the Stage 2 finding synthesizer on `AGY_QUEUE`.
    #[activity(name = ACTIVITY_SYNTHESIZE_FINDINGS)]
    pub fn synthesize_findings(_input: SynthesizeInput) -> Result<SynthesisOutcome, ActivityError> {
        unimplemented!()
    }
}
