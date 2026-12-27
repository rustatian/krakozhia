//! Temporal activity adapter and trait boundary for deterministic audit pass testing.

use std::time::Duration;

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::SpecialistLens;
use krakozhia_protocol::temporal::{
    DeduplicateInput, DeduplicateOutcome, ERR_TYPE_AUTH_EXPIRED, ERR_TYPE_INVALID_INPUT,
    GeneralReviewInput, PlanOutcome, PlanReviewInput, REVIEW_WORKER_QUEUE, SpecialistReviewInput,
    StepOutcome, VerifyBatchInput, VerifyBatchOutcome,
};
use temporalio_common::RetryPolicy;
use temporalio_sdk::{
    ActivityCancellationType, ActivityCloseTimeouts, ActivityExecutionError, ActivityOptions,
    WorkflowCancellationToken, WorkflowContext,
};

use super::AuditProgress;

use crate::activities::RemoteReviewActivities;
use crate::review::ReviewWorkflow;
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
    // 3 * 20m start_to_close + rate-limit/retry backoffs + KEDA cold-start slack.
    schedule_to_close: Duration::from_secs(75 * 60),
    start_to_close: Duration::from_secs(20 * 60),
    initial_interval: Duration::from_secs(10),
    maximum_interval: Duration::from_secs(120),
    maximum_attempts: 3,
};

const PLANNER_DEDUP_PROFILE: ActivityProfile = ActivityProfile {
    // 2 * 5m start_to_close + retry backoffs + KEDA cold-start slack.
    schedule_to_close: Duration::from_secs(18 * 60),
    start_to_close: Duration::from_secs(5 * 60),
    initial_interval: Duration::from_secs(5),
    maximum_interval: Duration::from_secs(60),
    maximum_attempts: 2,
};

const VERIFIER_PROFILE: ActivityProfile = ActivityProfile {
    // 2 * 15m start_to_close + rate-limit/retry backoffs + KEDA cold-start slack.
    schedule_to_close: Duration::from_secs(40 * 60),
    start_to_close: Duration::from_secs(15 * 60),
    initial_interval: Duration::from_secs(10),
    maximum_interval: Duration::from_secs(90),
    maximum_attempts: 2,
};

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
    async fn deduplicate_findings(
        &self,
        input: DeduplicateInput,
    ) -> Result<DeduplicateOutcome, AuditOpError>;
    async fn verify_findings(
        &self,
        input: VerifyBatchInput,
    ) -> Result<VerifyBatchOutcome, AuditOpError>;
    fn emit_progress(&self, progress: AuditProgress);
    fn is_cancelled(&self) -> bool;
    fn now(&self) -> DateTime<Utc>;
}

pub(crate) struct TemporalAuditOps<'a> {
    pub(crate) ctx: &'a WorkflowContext<ReviewWorkflow>,
    pub(crate) cancel: WorkflowCancellationToken,
}

impl TemporalAuditOps<'_> {
    fn map_err(&self, err: ActivityExecutionError) -> AuditOpError {
        if self.cancel.is_cancelled() || err.as_cancelled().is_some() {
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
        .cancellation_token(self.cancel.clone())
        .cancellation_type(ActivityCancellationType::WaitCancellationCompleted)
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
                self.opts(&PLANNER_DEDUP_PROFILE),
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

    async fn deduplicate_findings(
        &self,
        input: DeduplicateInput,
    ) -> Result<DeduplicateOutcome, AuditOpError> {
        self.ctx
            .execute_activity(
                RemoteReviewActivities::deduplicate_findings,
                input,
                self.opts(&PLANNER_DEDUP_PROFILE),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn verify_findings(
        &self,
        input: VerifyBatchInput,
    ) -> Result<VerifyBatchOutcome, AuditOpError> {
        self.ctx
            .execute_activity(
                RemoteReviewActivities::verify_findings,
                input,
                self.opts(&VERIFIER_PROFILE),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    fn emit_progress(&self, progress: AuditProgress) {
        let update_memo = self.ctx.state_mut(|s| s.apply_audit_progress(progress));
        if update_memo {
            crate::review::sync_memo(self.ctx);
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    fn now(&self) -> DateTime<Utc> {
        system_time_to_utc(self.ctx.workflow_time())
    }
}
