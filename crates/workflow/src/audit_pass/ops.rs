//! Temporal activity adapter and trait boundary for deterministic audit pass testing.

use std::time::Duration;

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::SpecialistLens;
use krakozhia_protocol::lsp::{LspWorkspacePrepareRequest, LspWorkspacePrepareResponse};
use krakozhia_protocol::temporal::{
    DeduplicateInput, DeduplicateOutcome, ERR_TYPE_AUTH_EXPIRED, ERR_TYPE_INVALID_INPUT,
    GeneralReviewInput, PlanOutcome, PlanReviewInput, REVIEW_WORKER_QUEUE, SpecialistReviewInput,
    StepOutcome, VerifyBatchInput, VerifyBatchOutcome,
};
use temporalio_common::{Priority, RetryPolicy};
use temporalio_sdk::{
    ActivityCancellationType, ActivityCloseTimeouts, ActivityExecutionError, ActivityOptions,
    WorkflowCancellationToken, WorkflowContext,
};

use super::AuditProgress;

use crate::activities::RemoteReviewActivities;
use crate::lsp_sync::LspWorkspaceActivities;
use crate::review::ReviewWorkflow;
use crate::system_time_to_utc;

const REVIEWER_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(60);
const LSP_PREPARE_SCHEDULE_TO_CLOSE: Duration = Duration::from_secs(420);
const LSP_PREPARE_START_TO_CLOSE: Duration = Duration::from_secs(390);
const LSP_PREPARE_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(30);
const LSP_PREPARE_MAX_ATTEMPTS: u32 = 2;

// Temporal Task Queue priority keys (1 = highest, 5 = lowest, default = 3).
// Higher priority for later stages drains in-progress reviews ahead of newly queued Stage 1 work.
const PRIORITY_STAGE_VERIFY: u32 = 1;
const PRIORITY_STAGE_DEDUP: u32 = 2;
const PRIORITY_STAGE_FIND: u32 = 3;

struct ActivityProfile {
    start_to_close: Duration,
    priority_key: u32,
    initial_interval: Duration,
    maximum_interval: Duration,
    maximum_attempts: u32,
}

const PLANNER_PROFILE: ActivityProfile = ActivityProfile {
    start_to_close: Duration::from_secs(5 * 60),
    priority_key: PRIORITY_STAGE_FIND,
    initial_interval: Duration::from_secs(5),
    maximum_interval: Duration::from_secs(60),
    maximum_attempts: 2,
};

const REVIEWER_PROFILE: ActivityProfile = ActivityProfile {
    start_to_close: Duration::from_secs(20 * 60),
    priority_key: PRIORITY_STAGE_FIND,
    initial_interval: Duration::from_secs(10),
    maximum_interval: Duration::from_secs(120),
    maximum_attempts: 3,
};

const DEDUPLICATOR_PROFILE: ActivityProfile = ActivityProfile {
    start_to_close: Duration::from_secs(5 * 60),
    priority_key: PRIORITY_STAGE_DEDUP,
    initial_interval: Duration::from_secs(5),
    maximum_interval: Duration::from_secs(60),
    maximum_attempts: 2,
};

const VERIFIER_PROFILE: ActivityProfile = ActivityProfile {
    start_to_close: Duration::from_secs(15 * 60),
    priority_key: PRIORITY_STAGE_VERIFY,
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
    async fn prepare_lsp_workspace(
        &self,
        input: LspWorkspacePrepareRequest,
    ) -> Result<Option<LspWorkspacePrepareResponse>, AuditOpError>;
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
        build_activity_options(profile, self.cancel.clone())
    }
}

fn build_activity_options(
    profile: &ActivityProfile,
    cancel: WorkflowCancellationToken,
) -> ActivityOptions {
    ActivityOptions::with_start_to_close_timeout(profile.start_to_close)
        .task_queue(REVIEW_WORKER_QUEUE.to_string())
        .heartbeat_timeout(REVIEWER_HEARTBEAT_TIMEOUT)
        .priority(
            Priority::builder()
                .priority_key(profile.priority_key)
                .build(),
        )
        .cancellation_token(cancel)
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

fn lsp_prepare_activity_options(cancel: WorkflowCancellationToken) -> ActivityOptions {
    ActivityOptions::with_close_timeouts(ActivityCloseTimeouts::ScheduleAndStartToClose {
        schedule_to_close: LSP_PREPARE_SCHEDULE_TO_CLOSE,
        start_to_close: LSP_PREPARE_START_TO_CLOSE,
    })
    .heartbeat_timeout(LSP_PREPARE_HEARTBEAT_TIMEOUT)
    .cancellation_token(cancel)
    .cancellation_type(ActivityCancellationType::WaitCancellationCompleted)
    .retry_policy(
        RetryPolicy::builder()
            .initial_interval(Duration::from_secs(3))
            .backoff_coefficient(2.0)
            .maximum_interval(Duration::from_secs(15))
            .maximum_attempts(LSP_PREPARE_MAX_ATTEMPTS)
            .non_retryable_error_types(vec![ERR_TYPE_INVALID_INPUT.to_string()])
            .build(),
    )
    .build()
}

impl AuditOps for TemporalAuditOps<'_> {
    async fn prepare_lsp_workspace(
        &self,
        input: LspWorkspacePrepareRequest,
    ) -> Result<Option<LspWorkspacePrepareResponse>, AuditOpError> {
        self.ctx
            .execute_activity(
                LspWorkspaceActivities::prepare_lsp_workspace,
                input,
                lsp_prepare_activity_options(self.cancel.clone()),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn plan_review(&self, input: PlanReviewInput) -> Result<PlanOutcome, AuditOpError> {
        self.ctx
            .execute_activity(
                RemoteReviewActivities::plan_review,
                input,
                self.opts(&PLANNER_PROFILE),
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
                self.opts(&DEDUPLICATOR_PROFILE),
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

#[cfg(test)]
mod tests {
    use super::*;

    struct ProfileCase {
        name: &'static str,
        profile: &'static ActivityProfile,
        expected_start_to_close: Duration,
        expected_priority_key: u32,
    }

    #[test]
    fn activity_options_use_start_to_close_and_stage_priority_ordering() {
        let cases = [
            ProfileCase {
                name: "planner",
                profile: &PLANNER_PROFILE,
                expected_start_to_close: Duration::from_secs(5 * 60),
                expected_priority_key: 3,
            },
            ProfileCase {
                name: "reviewer",
                profile: &REVIEWER_PROFILE,
                expected_start_to_close: Duration::from_secs(20 * 60),
                expected_priority_key: 3,
            },
            ProfileCase {
                name: "deduplicator",
                profile: &DEDUPLICATOR_PROFILE,
                expected_start_to_close: Duration::from_secs(5 * 60),
                expected_priority_key: 2,
            },
            ProfileCase {
                name: "verifier",
                profile: &VERIFIER_PROFILE,
                expected_start_to_close: Duration::from_secs(15 * 60),
                expected_priority_key: 1,
            },
        ];

        for case in cases {
            let opts = build_activity_options(case.profile, WorkflowCancellationToken::new());
            assert_eq!(
                opts.close_timeouts.start_to_close(),
                Some(case.expected_start_to_close),
                "{}: start_to_close mismatch",
                case.name
            );
            assert_eq!(
                opts.close_timeouts.schedule_to_close(),
                None,
                "{}: schedule_to_close must be omitted to avoid queue-wait timeouts",
                case.name
            );
            assert_eq!(
                opts.schedule_to_start_timeout, None,
                "{}: schedule_to_start_timeout must be omitted",
                case.name
            );
            assert_eq!(
                opts.heartbeat_timeout,
                Some(REVIEWER_HEARTBEAT_TIMEOUT),
                "{}: heartbeat_timeout mismatch",
                case.name
            );
            assert_eq!(
                opts.priority.as_ref().and_then(|p| p.priority_key),
                Some(case.expected_priority_key),
                "{}: priority_key mismatch",
                case.name
            );
        }

        const {
            assert!(VERIFIER_PROFILE.priority_key < DEDUPLICATOR_PROFILE.priority_key);
            assert!(DEDUPLICATOR_PROFILE.priority_key < PLANNER_PROFILE.priority_key);
            assert!(PLANNER_PROFILE.priority_key == REVIEWER_PROFILE.priority_key);
        }
    }

    #[test]
    fn lsp_prepare_activity_options_match_workflow_queue_contract() {
        let opts = lsp_prepare_activity_options(WorkflowCancellationToken::new());
        let schedule_to_close = opts
            .close_timeouts
            .schedule_to_close()
            .expect("schedule_to_close must be set");
        let start_to_close = opts
            .close_timeouts
            .start_to_close()
            .expect("start_to_close must be set");
        assert_eq!(schedule_to_close, Duration::from_secs(420));
        assert_eq!(start_to_close, Duration::from_secs(390));
        assert!(schedule_to_close >= start_to_close);
        assert!(start_to_close > crate::lsp_sync::LSP_PREPARE_HTTP_TIMEOUT);
        assert_eq!(opts.heartbeat_timeout, Some(Duration::from_secs(30)));
        assert_eq!(opts.task_queue, None);
        assert_eq!(
            opts.cancellation_type,
            ActivityCancellationType::WaitCancellationCompleted
        );
        let retry = opts.retry_policy.expect("retry policy must be set");
        assert_eq!(retry.initial_interval(), Duration::from_secs(3));
        assert_eq!(retry.backoff_coefficient(), 2.0);
        assert_eq!(retry.maximum_interval(), Some(Duration::from_secs(15)));
        assert_eq!(retry.maximum_attempts(), 2);
        assert_eq!(
            retry.non_retryable_error_types(),
            vec![ERR_TYPE_INVALID_INPUT.to_string()]
        );
    }
}
