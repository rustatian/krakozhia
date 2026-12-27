//! Entity workflow `ReviewWorkflow` for review state and `AuditPassWorkflow` execution.

pub(crate) mod render;
mod state;
#[cfg(test)]
mod tests;
mod validate;

use std::error::Error as StdError;

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{ReviewAuditDetailResponse, ReviewModelConfig};
use krakozhia_protocol::review::{
    Review, ReviewDetail, ReviewRevision, ReviewRevisionInfo, ReviewStatus,
};
use krakozhia_protocol::temporal::{
    AuditPassWorkflowInput, AuditPassWorkflowOutput, AuditProgress, CancelAuditInput,
    PushRevisionInput, QUERY_GET_STATE, REVIEW_MEMO_KEY, ReviewWorkflowInput, ReviewWorkflowOutput,
    ReviewWorkflowState, SIGNAL_AUDIT_PROGRESS, SubmitFixPlanInput, SubmitTriageInput,
    UPDATE_CANCEL_AUDIT, UPDATE_PUSH_REVISION, UPDATE_STATUS, UPDATE_SUBMIT_FIX_PLAN,
    UPDATE_SUBMIT_TRIAGE, UpdateReviewStatusInput, WORKFLOW_REVIEW, audit_pass_workflow_id,
};
use temporalio_common::MemoValue;
use temporalio_macros::{workflow, workflow_methods};
use temporalio_sdk::{
    ChildWorkflowCancellationType, ChildWorkflowOptions, ParentClosePolicy, SyncWorkflowContext,
    WorkflowCancellationToken, WorkflowContext, WorkflowContextView, WorkflowResult,
    WorkflowTermination,
};

use self::state::{AuditedSnapshotBaseline, EnqueueAuditRequest};
use crate::audit_pass::AuditPassWorkflow;
use crate::system_time_to_utc;

pub(crate) type BoxErr = Box<dyn StdError + Send + Sync>;

pub(crate) fn val_err(msg: impl Into<String>) -> BoxErr {
    msg.into().into()
}

/// Entity workflow that owns one review, its revisions, audits, findings, and triage state.
#[workflow]
pub struct ReviewWorkflow {
    pub(crate) detail: ReviewDetail,
    pub(crate) models: ReviewModelConfig,
    pub(crate) prior_audit: Option<ReviewAuditDetailResponse>,
    pub(crate) last_audited_baseline: Option<AuditedSnapshotBaseline>,
    pub(crate) pending_audit: Option<AuditPassWorkflowInput>,
    pub(crate) active_cancel: Option<WorkflowCancellationToken>,
    pub(crate) cancel_reason: String,
    pub(crate) next_finding_id: i64,
    pub(crate) audit_seq: u32,
    pub(crate) file_count: i32,
    pub(crate) added_lines: i32,
    pub(crate) deleted_lines: i32,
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

    #[signal(name = SIGNAL_AUDIT_PROGRESS)]
    pub fn audit_progress(&mut self, ctx: &mut SyncWorkflowContext<Self>, progress: AuditProgress) {
        if self.apply_audit_progress(progress) {
            self.sync_memo_sync(ctx);
        }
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

    #[update_validator(submit_triage)]
    fn validate_submit_triage(
        &self,
        _ctx: &WorkflowContextView,
        input: &SubmitTriageInput,
    ) -> Result<(), BoxErr> {
        self.check_submit_triage(input)
    }

    #[update(name = UPDATE_SUBMIT_TRIAGE)]
    pub fn submit_triage(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: SubmitTriageInput,
    ) -> ReviewWorkflowState {
        self.apply_update(ctx, |wf, now| wf.apply_submit_triage(now, input))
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
            if ctx.state(Self::is_closed) {
                break;
            }

            if let Some(child_input) = ctx.state_mut(|s| s.pending_audit.take()) {
                run_child_audit_pass(ctx, child_input).await?;
                sync_memo(ctx);
                continue;
            }

            ctx.wait_condition(|s| s.pending_audit.is_some() || s.is_closed())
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
            snapshot_origin: input.snapshot_origin,
            created_at: now,
            ..Default::default()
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
            ..Default::default()
        };

        let mut wf = Self {
            detail: ReviewDetail {
                review,
                revisions: vec![rev_info],
                revision,
                latest_audit: None,
            },
            models: input.models,
            prior_audit: None,
            last_audited_baseline: None,
            pending_audit: None,
            active_cancel: None,
            cancel_reason: String::new(),
            next_finding_id: 1,
            audit_seq: 0,
            file_count: input.file_count,
            added_lines: input.added_lines,
            deleted_lines: input.deleted_lines,
        };

        wf.enqueue_audit(
            now,
            EnqueueAuditRequest {
                snapshot_key: input.snapshot_key,
                base: None,
                prior_triage_md: String::new(),
                gate: input.gate,
            },
        );
        wf
    }
}

fn sync_memo(ctx: &WorkflowContext<ReviewWorkflow>) {
    let summary = ctx.state(ReviewWorkflow::build_summary);
    let _ = ctx.upsert_memo([(REVIEW_MEMO_KEY, Some(MemoValue::new(summary)))]);
}

async fn run_child_audit_pass(
    ctx: &mut WorkflowContext<ReviewWorkflow>,
    child_input: AuditPassWorkflowInput,
) -> WorkflowResult<()> {
    let audit_cancel = ctx.cancellation_token().child_token();
    ctx.state_mut(|s| {
        s.active_cancel = Some(audit_cancel.clone());
        s.cancel_reason.clear();
    });

    let snapshot_key = child_input.ctx.snapshot_key.clone();
    let child_wf_id = audit_pass_workflow_id(&child_input.ctx.review_id, &child_input.ctx.audit_id);
    let opts = ChildWorkflowOptions::builder()
        .workflow_id(child_wf_id)
        .parent_close_policy(ParentClosePolicy::RequestCancel)
        .cancel_type(ChildWorkflowCancellationType::WaitCancellationCompleted)
        .cancellation_token(audit_cancel)
        .build();

    let cancelled_output = || AuditPassWorkflowOutput {
        cancelled: true,
        ..Default::default()
    };
    let outcome = match ctx
        .start_child_workflow(AuditPassWorkflow::run, child_input, opts)
        .await
    {
        Ok(started) => match started.result().await {
            Ok(output) => Ok(output),
            Err(err) if err.as_cancelled().is_some() => Ok(cancelled_output()),
            Err(err) => Err(err.to_string()),
        },
        Err(err) if err.as_cancelled().is_some() => Ok(cancelled_output()),
        Err(err) => Err(err.to_string()),
    };

    ctx.state_mut(|s| {
        s.active_cancel = None;
    });

    let now = system_time_to_utc(ctx.workflow_time());
    match outcome {
        Ok(output) => {
            if output.cancelled && ctx.cancellation_token().is_cancelled() {
                return Err(WorkflowTermination::cancelled());
            }
            ctx.state_mut(|s| s.finalize_audit_results(&snapshot_key, output, now));
        }
        Err(err) => {
            ctx.state_mut(|s| s.finalize_audit_error(&err, now));
        }
    }
    Ok(())
}
