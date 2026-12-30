//! Entity workflow `ReviewWorkflow` with in-process audit pass execution and trusted KB history sync.

pub(crate) mod payload_gate;
pub(crate) mod render;
mod state;
#[cfg(test)]
mod tests;
mod validate;

use std::error::Error as StdError;
use std::time::Duration;

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::ReviewAuditDetailResponse;
use krakozhia_protocol::review::{
    Review, ReviewDetail, ReviewRevision, ReviewRevisionInfo, ReviewStatus,
};
use krakozhia_protocol::temporal::{
    CancelAuditInput, ERR_TYPE_INVALID_INPUT, PushRevisionInput, QUERY_GET_STATE, REVIEW_MEMO_KEY,
    ReviewWorkflowInput, ReviewWorkflowOutput, ReviewWorkflowState, SubmitFixPlanInput,
    UPDATE_CANCEL_AUDIT, UPDATE_PUSH_REVISION, UPDATE_STATUS, UPDATE_SUBMIT_FIX_PLAN,
    UpdateReviewStatusInput, WORKFLOW_REVIEW,
};
use temporalio_common::{MemoValue, RetryPolicy};
use temporalio_macros::{workflow, workflow_methods};
use temporalio_sdk::{
    ActivityCancellationType, ActivityCloseTimeouts, ActivityOptions, SyncWorkflowContext,
    WorkflowCancellationToken, WorkflowContext, WorkflowContextView, WorkflowResult,
    WorkflowTermination,
};

use self::payload_gate::{GateAction, PayloadGate, check_payload_gate};
use self::state::{AuditedSnapshotBaseline, EnqueueAuditRequest};
use crate::audit_pass::{AuditPassInput, TemporalAuditOps, execute_audit_pass};
use crate::kb_sync::KbSyncActivities;
use crate::lsp_sync::LspWorkspaceActivities;
use crate::system_time_to_utc;

const KB_SYNC_SCHEDULE_TO_CLOSE: Duration = Duration::from_secs(150);
const KB_SYNC_START_TO_CLOSE: Duration = Duration::from_secs(20);
const KB_SYNC_MAX_ATTEMPTS: u32 = 5;
const LSP_DELETE_SCHEDULE_TO_CLOSE: Duration = Duration::from_secs(60);
const LSP_DELETE_START_TO_CLOSE: Duration = Duration::from_secs(20);
const LSP_DELETE_MAX_ATTEMPTS: u32 = 3;

pub(crate) type BoxErr = Box<dyn StdError + Send + Sync>;

pub(crate) fn val_err(msg: impl Into<String>) -> BoxErr {
    msg.into().into()
}

/// Entity workflow that owns one review, its revisions, in-process audit passes, and KB sync.
#[workflow]
pub struct ReviewWorkflow {
    pub(crate) detail: ReviewDetail,
    pub(crate) revision_history: Vec<ReviewRevision>,
    pub(crate) audit_history: Vec<ReviewAuditDetailResponse>,
    pub(crate) last_audited_baseline: Option<AuditedSnapshotBaseline>,
    pub(crate) pending_audit: Option<AuditPassInput>,
    pub(crate) kb_sync_needed: bool,
    pub(crate) audit_warnings: Vec<String>,
    pub(crate) state_payload_warning: Option<String>,
    pub(crate) kb_sync_warnings: Vec<String>,
    pub(crate) active_cancel: Option<WorkflowCancellationToken>,
    pub(crate) cancel_reason: String,
    pub(crate) next_finding_id: i64,
    pub(crate) audit_seq: u32,
}

#[workflow_methods]
impl ReviewWorkflow {
    #[init]
    fn new(ctx: &WorkflowContextView, input: ReviewWorkflowInput) -> Self {
        let now = system_time_to_utc(ctx.start_time());
        Self::from_input(now, input)
    }

    #[query(name = QUERY_GET_STATE)]
    pub fn get_state(&self, _ctx: &WorkflowContextView) -> ReviewWorkflowState {
        self.snapshot_state()
    }

    #[update_validator(push_revision)]
    fn validate_push_revision(
        &self,
        _ctx: &WorkflowContextView,
        input: &PushRevisionInput,
    ) -> Result<(), BoxErr> {
        self.check_push_revision(input)
    }

    #[update(name = UPDATE_PUSH_REVISION)]
    pub fn push_revision(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: PushRevisionInput,
    ) -> ReviewWorkflowState {
        self.apply_update(ctx, |wf, now| wf.apply_push_revision(now, input))
    }

    #[update_validator(submit_fix_plan)]
    fn validate_submit_fix_plan(
        &self,
        _ctx: &WorkflowContextView,
        input: &SubmitFixPlanInput,
    ) -> Result<(), BoxErr> {
        self.check_submit_fix_plan(input)
    }

    #[update(name = UPDATE_SUBMIT_FIX_PLAN)]
    pub fn submit_fix_plan(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: SubmitFixPlanInput,
    ) -> ReviewWorkflowState {
        self.apply_update(ctx, |wf, now| wf.apply_submit_fix_plan(now, input))
    }

    #[update_validator(update_status)]
    fn validate_update_status(
        &self,
        _ctx: &WorkflowContextView,
        input: &UpdateReviewStatusInput,
    ) -> Result<(), BoxErr> {
        self.check_update_status(input)
    }

    #[update(name = UPDATE_STATUS)]
    pub fn update_status(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: UpdateReviewStatusInput,
    ) -> ReviewWorkflowState {
        self.apply_update(ctx, |wf, now| wf.apply_update_status(now, input))
    }

    #[update_validator(cancel_audit)]
    fn validate_cancel_audit(
        &self,
        _ctx: &WorkflowContextView,
        input: &CancelAuditInput,
    ) -> Result<(), BoxErr> {
        self.check_cancel_audit(input)
    }

    #[update(name = UPDATE_CANCEL_AUDIT)]
    pub fn cancel_audit(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: CancelAuditInput,
    ) -> ReviewWorkflowState {
        self.apply_update(ctx, |wf, now| wf.apply_cancel_audit(now, input))
    }

    #[run(name = WORKFLOW_REVIEW)]
    pub async fn run(ctx: &mut WorkflowContext<Self>) -> WorkflowResult<ReviewWorkflowOutput> {
        sync_memo(ctx);

        loop {
            if let Some(audit_input) = ctx.state_mut(|s| s.pending_audit.take()) {
                run_inlined_audit_pass(ctx, audit_input).await?;
                sync_memo(ctx);
            }

            while ctx.state_mut(|s| std::mem::take(&mut s.kb_sync_needed)) {
                run_kb_sync(ctx).await?;
            }

            if ctx.state(Self::is_closed) {
                run_lsp_cleanup(ctx).await;
                break;
            }

            ctx.wait_condition(|s| s.pending_audit.is_some() || s.kb_sync_needed || s.is_closed())
                .await?;
        }

        sync_memo(ctx);
        Ok(ctx.state(|s| ReviewWorkflowOutput {
            review_id: s.detail.review.id.clone(),
            status: s.detail.review.status,
        }))
    }
}

impl ReviewWorkflow {
    fn apply_update(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        apply: impl FnOnce(&mut Self, DateTime<Utc>),
    ) -> ReviewWorkflowState {
        apply(self, system_time_to_utc(ctx.workflow_time()));
        self.sync_memo_sync(ctx);
        self.snapshot_state()
    }

    pub(crate) fn from_input(now: DateTime<Utc>, input: ReviewWorkflowInput) -> Self {
        let review_id = input.review_id.trim().to_string();
        let rev_info = ReviewRevisionInfo {
            revision: 1,
            head_sha: input.head_sha.clone(),
            step_summary_md: String::new(),
            created_at: now,
        };
        let revision = ReviewRevision {
            review_id: review_id.clone(),
            revision: 1,
            base_sha: input.base_sha.clone(),
            head_sha: input.head_sha,
            summary_md: input.summary_md,
            step_summary_md: String::new(),
            snapshot_key: input.snapshot_key.clone(),
            file_count: input.file_count,
            added_lines: input.added_lines,
            deleted_lines: input.deleted_lines,
            gate: Some(input.gate.clone()),
            created_at: now,
        };
        let review = Review {
            id: review_id,
            project: input.project,
            repo_full_name: input.repo_full_name,
            title: input.title,
            branch: input.branch,
            base_ref: input.base_ref,
            base_sha: input.base_sha,
            status: ReviewStatus::Open,
            current_revision: 1,
            created_at: now,
            updated_at: now,
        };

        let mut wf = Self {
            detail: ReviewDetail {
                review,
                revisions: vec![rev_info],
                revision: revision.clone(),
                latest_audit: None,
            },
            revision_history: vec![revision],
            audit_history: Vec::new(),
            last_audited_baseline: None,
            pending_audit: None,
            kb_sync_needed: false,
            audit_warnings: Vec::new(),
            state_payload_warning: None,
            kb_sync_warnings: Vec::new(),
            active_cancel: None,
            cancel_reason: String::new(),
            next_finding_id: 1,
            audit_seq: 0,
        };

        wf.enqueue_audit(
            now,
            EnqueueAuditRequest {
                snapshot_key: input.snapshot_key,
                base: None,
                prior_decisions_md: String::new(),
                gate: input.gate,
            },
        );
        wf.refresh_state_payload_warning();
        wf
    }
}

pub(crate) fn sync_memo(ctx: &WorkflowContext<ReviewWorkflow>) {
    let summary = ctx.state(ReviewWorkflow::build_summary);
    let _ = ctx.upsert_memo([(REVIEW_MEMO_KEY, Some(MemoValue::new(summary)))]);
}

async fn run_inlined_audit_pass(
    ctx: &mut WorkflowContext<ReviewWorkflow>,
    audit_input: AuditPassInput,
) -> WorkflowResult<()> {
    let audit_cancel = ctx.cancellation_token().child_token();
    ctx.state_mut(|s| {
        s.active_cancel = Some(audit_cancel.clone());
        s.cancel_reason.clear();
    });

    let snapshot_key = audit_input.ctx.snapshot_key.clone();
    let ops = TemporalAuditOps {
        ctx,
        cancel: audit_cancel,
    };
    let output = execute_audit_pass(&ops, &audit_input).await;

    ctx.state_mut(|s| {
        s.active_cancel = None;
    });

    let now = system_time_to_utc(ctx.workflow_time());
    if output.cancelled && ctx.cancellation_token().is_cancelled() {
        return Err(WorkflowTermination::cancelled());
    }
    ctx.state_mut(|s| s.finalize_audit_results(&snapshot_key, output, now));
    Ok(())
}

fn kb_sync_activity_options(ctx: &WorkflowContext<ReviewWorkflow>) -> ActivityOptions {
    ActivityOptions::with_close_timeouts(ActivityCloseTimeouts::ScheduleAndStartToClose {
        schedule_to_close: KB_SYNC_SCHEDULE_TO_CLOSE,
        start_to_close: KB_SYNC_START_TO_CLOSE,
    })
    .cancellation_token(ctx.cancellation_token())
    .cancellation_type(ActivityCancellationType::TryCancel)
    .retry_policy(
        RetryPolicy::builder()
            .initial_interval(Duration::from_secs(2))
            .backoff_coefficient(2.0)
            .maximum_interval(Duration::from_secs(30))
            .maximum_attempts(KB_SYNC_MAX_ATTEMPTS)
            .non_retryable_error_types(vec![ERR_TYPE_INVALID_INPUT.to_string()])
            .build(),
    )
    .build()
}

async fn run_kb_sync(ctx: &mut WorkflowContext<ReviewWorkflow>) -> WorkflowResult<()> {
    let payload = ctx.state(ReviewWorkflow::build_kb_sync_payload);
    let mut warnings = Vec::new();
    let run_activity = match check_payload_gate("KB sync", &payload, GateAction::SkipActivity) {
        PayloadGate::Ok => true,
        PayloadGate::Warn(msg) => {
            warnings.push(msg);
            true
        }
        PayloadGate::Exceeded(msg) => {
            warnings.push(msg);
            false
        }
    };

    if !warnings.is_empty() && !ctx.is_replaying() {
        for warning in &warnings {
            tracing::warn!(%warning, "krakozhia-kb review sync payload gate triggered");
        }
    }

    let mut project_changed = false;
    if run_activity {
        let opts = kb_sync_activity_options(ctx);
        match ctx
            .execute_activity(KbSyncActivities::sync_review_to_kb, payload, opts)
            .await
        {
            Ok(Some(canonical_slug)) => {
                project_changed = ctx.state_mut(|s| s.set_canonical_project(&canonical_slug));
            }
            Ok(None) => {}
            Err(err) => {
                if ctx.cancellation_token().is_cancelled() || err.as_cancelled().is_some() {
                    return Err(WorkflowTermination::cancelled());
                }
                // KB sync is non-blocking so a brief KB outage never blocks a review.
                if !ctx.is_replaying() {
                    tracing::warn!(error = %err, "krakozhia-kb review sync failed");
                }
                let msg = if ctx.state(ReviewWorkflow::is_closed) {
                    "KB sync failed while closing review. Review state in Temporal is complete, but krakozhia-kb is stale."
                } else {
                    "KB sync failed. Review state stays in Temporal and will retry on the next update."
                };
                warnings.push(msg.to_string());
            }
        }
    }

    let warnings_changed = ctx.state_mut(|s| s.set_kb_sync_warnings(warnings));
    if project_changed || warnings_changed {
        sync_memo(ctx);
    }
    Ok(())
}

fn lsp_delete_activity_options(cancel: WorkflowCancellationToken) -> ActivityOptions {
    ActivityOptions::with_close_timeouts(ActivityCloseTimeouts::ScheduleAndStartToClose {
        schedule_to_close: LSP_DELETE_SCHEDULE_TO_CLOSE,
        start_to_close: LSP_DELETE_START_TO_CLOSE,
    })
    .cancellation_token(cancel)
    .cancellation_type(ActivityCancellationType::TryCancel)
    .retry_policy(
        RetryPolicy::builder()
            .initial_interval(Duration::from_secs(2))
            .backoff_coefficient(2.0)
            .maximum_interval(Duration::from_secs(10))
            .maximum_attempts(LSP_DELETE_MAX_ATTEMPTS)
            .non_retryable_error_types(vec![ERR_TYPE_INVALID_INPUT.to_string()])
            .build(),
    )
    .build()
}

async fn run_lsp_cleanup(ctx: &mut WorkflowContext<ReviewWorkflow>) {
    let review_id = ctx.state(|s| s.detail.review.id.clone());
    let opts = lsp_delete_activity_options(ctx.cancellation_token());
    if let Err(err) = ctx
        .execute_activity(
            LspWorkspaceActivities::delete_lsp_workspace,
            review_id,
            opts,
        )
        .await
        && !ctx.is_replaying()
    {
        tracing::warn!(error = %err, "krakozhia-lsp workspace cleanup failed");
    }
}

#[cfg(test)]
mod lsp_delete_tests {
    use super::*;

    #[test]
    fn lsp_delete_activity_options_keep_headroom_over_http_timeout() {
        let opts = lsp_delete_activity_options(WorkflowCancellationToken::new());
        let schedule_to_close = opts
            .close_timeouts
            .schedule_to_close()
            .expect("schedule_to_close must be set");
        let start_to_close = opts
            .close_timeouts
            .start_to_close()
            .expect("start_to_close must be set");
        assert_eq!(schedule_to_close, Duration::from_secs(60));
        assert_eq!(start_to_close, Duration::from_secs(20));
        assert!(schedule_to_close >= start_to_close);
        assert!(start_to_close > crate::lsp_sync::LSP_DELETE_HTTP_TIMEOUT);
        assert_eq!(opts.task_queue, None);
        assert_eq!(opts.cancellation_type, ActivityCancellationType::TryCancel);
        let retry = opts.retry_policy.expect("retry policy must be set");
        assert_eq!(retry.initial_interval(), Duration::from_secs(2));
        assert_eq!(retry.backoff_coefficient(), 2.0);
        assert_eq!(retry.maximum_interval(), Some(Duration::from_secs(10)));
        assert_eq!(retry.maximum_attempts(), 3);
        assert_eq!(
            retry.non_retryable_error_types(),
            vec![ERR_TYPE_INVALID_INPUT.to_string()]
        );
    }
}
