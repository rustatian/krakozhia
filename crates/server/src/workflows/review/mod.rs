//! Long-lived Temporal entity workflow `ReviewWorkflow` owning review state and spawning `AuditPassWorkflow` children.

mod render;
mod state;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{ReviewAuditDetailResponse, ReviewAuditMode, ReviewModelConfig};
use krakozhia_protocol::error::validate_review_id;
use krakozhia_protocol::review::{
    Review, ReviewDetail, ReviewRevision, ReviewRevisionInfo, ReviewStatus, RevisionStatus,
};
use krakozhia_protocol::temporal::{
    AuditPassWorkflowInput, AuditPassWorkflowOutput, AuditProgressEvent, CancelAuditInput,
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

use self::state::EnqueueAuditRequest;
use super::audit_pass::AuditPassWorkflow;

pub(crate) type BoxErr = Box<dyn StdError + Send + Sync>;

pub(crate) fn val_err(msg: impl Into<String>) -> BoxErr {
    Box::new(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        msg.into(),
    ))
}

fn system_time_to_utc(raw: Option<SystemTime>) -> DateTime<Utc> {
    DateTime::<Utc>::from(raw.unwrap_or(UNIX_EPOCH))
}

fn sanitize_workflow_review_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if validate_review_id(trimmed).is_ok() {
        return trimmed.to_string();
    }
    let clean: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .skip_while(|c| !c.is_ascii_alphanumeric())
        .take(64)
        .collect();
    if clean.is_empty() {
        "rev-invalid".to_string()
    } else {
        clean
    }
}

/// Long-lived entity workflow owning one code review, its revisions, audits, findings, and triage state.
#[workflow]
pub struct ReviewWorkflow {
    pub(crate) detail: ReviewDetail,
    pub(crate) models: ReviewModelConfig,
    pub(crate) prior_audit: Option<ReviewAuditDetailResponse>,
    pub(crate) last_audited_snapshot_key: Option<String>,
    pub(crate) pending_audit: Option<AuditPassWorkflowInput>,
    pub(crate) active_cancel: Option<WorkflowCancellationToken>,
    pub(crate) cancel_reason: String,
    pub(crate) next_finding_id: i64,
    pub(crate) next_run_id: i64,
    pub(crate) audit_seq: u32,
    pub(crate) node_sessions: BTreeMap<String, String>,
    pub(crate) file_count: i32,
    pub(crate) added_lines: i32,
    pub(crate) deleted_lines: i32,
}

#[workflow_methods]
impl ReviewWorkflow {
    /// Initializes a new review workflow from Revision 1 input.
    #[init]
    fn new(ctx: &WorkflowContextView, input: ReviewWorkflowInput) -> Self {
        let now = system_time_to_utc(ctx.start_time());
        let review_id = sanitize_workflow_review_id(&input.review_id);
        let revision = ReviewRevision {
            review_id: review_id.clone(),
            revision: 1,
            base_sha: input.base_sha.clone(),
            head_sha: input.head_sha.clone(),
            summary_md: input.summary_md.clone(),
            step_summary_md: String::new(),
            tests: input.tests.clone(),
            snapshot_origin: input.snapshot_origin,
            status: RevisionStatus::Ready,
            source_agent: input.source_agent.clone(),
            created_at: now,
        };
        let rev_info = ReviewRevisionInfo {
            revision: 1,
            head_sha: input.head_sha.clone(),
            step_summary_md: String::new(),
            status: RevisionStatus::Ready,
            source_agent: input.source_agent.clone(),
            created_at: now,
        };
        let review = Review {
            id: review_id,
            project: input.project.clone(),
            repo_full_name: input.repo_full_name.clone(),
            title: input.title.clone(),
            branch: input.branch.clone(),
            base_ref: input.base_ref.clone(),
            base_sha: input.base_sha.clone(),
            design_doc_md: input.design_doc_md.clone(),
            status: ReviewStatus::Open,
            current_revision: 1,
            created_at: now,
            updated_at: now,
        };

        let mut wf = Self {
            detail: ReviewDetail {
                review,
                revisions: vec![rev_info],
                revision,
                latest_audit: None,
            },
            models: input.models.clone(),
            prior_audit: None,
            last_audited_snapshot_key: None,
            pending_audit: None,
            active_cancel: None,
            cancel_reason: String::new(),
            next_finding_id: 1,
            next_run_id: 1,
            audit_seq: 0,
            node_sessions: BTreeMap::new(),
            file_count: input.file_count,
            added_lines: input.added_lines,
            deleted_lines: input.deleted_lines,
        };

        if !input.skip_audit {
            wf.enqueue_audit(
                now,
                EnqueueAuditRequest {
                    mode: ReviewAuditMode::Full,
                    base_revision: 0,
                    snapshot_key: input.snapshot_key,
                    base_snapshot_key: None,
                    prior_triage_md: String::new(),
                    gate: input.gate,
                    models: input.models,
                },
            );
        }
        wf
    }

    /// Returns the complete current review state and derived actionable phase.
    #[query(name = QUERY_GET_STATE)]
    pub fn get_state(&self, _ctx: &WorkflowContextView) -> ReviewWorkflowState {
        self.snapshot_state()
    }

    /// Receives live per-step progress signals emitted by the active `AuditPassWorkflow` child.
    #[signal(name = SIGNAL_AUDIT_PROGRESS)]
    pub fn audit_progress(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        event: AuditProgressEvent,
    ) {
        self.apply_audit_progress(event);
        self.sync_memo_sync(ctx);
    }

    #[update_validator(push_revision)]
    fn validate_push_revision(
        &self,
        _ctx: &WorkflowContextView,
        input: &PushRevisionInput,
    ) -> Result<(), BoxErr> {
        self.check_push_revision(input)
    }

    /// Appends Revision N+1, marks fixed findings, and queues a delta audit unless skipped.
    #[update(name = UPDATE_PUSH_REVISION)]
    pub fn push_revision(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: PushRevisionInput,
    ) -> ReviewWorkflowState {
        let now = system_time_to_utc(ctx.workflow_time());
        self.apply_push_revision(now, input);
        self.sync_memo_sync(ctx);
        self.snapshot_state()
    }

    #[update_validator(submit_triage)]
    fn validate_submit_triage(
        &self,
        _ctx: &WorkflowContextView,
        input: &SubmitTriageInput,
    ) -> Result<(), BoxErr> {
        self.check_submit_triage(input)
    }

    /// Records verified main-agent triage verdicts and moves the audit to `AwaitingHuman`.
    #[update(name = UPDATE_SUBMIT_TRIAGE)]
    pub fn submit_triage(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: SubmitTriageInput,
    ) -> ReviewWorkflowState {
        let now = system_time_to_utc(ctx.workflow_time());
        self.apply_submit_triage(now, input);
        self.sync_memo_sync(ctx);
        self.snapshot_state()
    }

    #[update_validator(submit_fix_plan)]
    fn validate_submit_fix_plan(
        &self,
        _ctx: &WorkflowContextView,
        input: &SubmitFixPlanInput,
    ) -> Result<(), BoxErr> {
        self.check_submit_fix_plan(input)
    }

    /// Records human fix-queue decisions and transitions the audit to `FixesApproved` or `Completed`.
    #[update(name = UPDATE_SUBMIT_FIX_PLAN)]
    pub fn submit_fix_plan(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: SubmitFixPlanInput,
    ) -> ReviewWorkflowState {
        let now = system_time_to_utc(ctx.workflow_time());
        self.apply_submit_fix_plan(now, input);
        self.sync_memo_sync(ctx);
        self.snapshot_state()
    }

    #[update_validator(update_status)]
    fn validate_update_status(
        &self,
        _ctx: &WorkflowContextView,
        input: &UpdateReviewStatusInput,
    ) -> Result<(), BoxErr> {
        self.check_update_status(input)
    }

    /// Transitions review lifecycle status (`Open`, `ChangesRequested`, `Approved`, `Archived`).
    #[update(name = UPDATE_STATUS)]
    pub fn update_status(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: UpdateReviewStatusInput,
    ) -> ReviewWorkflowState {
        let now = system_time_to_utc(ctx.workflow_time());
        self.apply_update_status(now, input);
        self.sync_memo_sync(ctx);
        self.snapshot_state()
    }

    #[update_validator(cancel_audit)]
    fn validate_cancel_audit(
        &self,
        _ctx: &WorkflowContextView,
        input: &CancelAuditInput,
    ) -> Result<(), BoxErr> {
        self.check_cancel_audit(input)
    }

    /// Cancels an active, queued, or nonterminal audit inside this review workflow.
    #[update(name = UPDATE_CANCEL_AUDIT)]
    pub fn cancel_audit(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: CancelAuditInput,
    ) -> ReviewWorkflowState {
        let now = system_time_to_utc(ctx.workflow_time());
        self.apply_cancel_audit(now, input);
        self.sync_memo_sync(ctx);
        self.snapshot_state()
    }

    /// Drives queued `AuditPassWorkflow` child executions until the review is approved or archived.
    #[run(name = WORKFLOW_REVIEW)]
    pub async fn run(ctx: &mut WorkflowContext<Self>) -> WorkflowResult<ReviewWorkflowOutput> {
        let init_summary = ctx.state(|s| s.build_summary());
        let _ = ctx.upsert_memo([(REVIEW_MEMO_KEY, Some(MemoValue::new(init_summary)))]);

        loop {
            if ctx.state(|s| s.is_closed()) {
                break;
            }

            let pending = ctx.state_mut(|s| s.pending_audit.take());
            if let Some(child_input) = pending {
                run_child_audit_pass(ctx, child_input).await?;
                let summary = ctx.state(|s| s.build_summary());
                let _ = ctx.upsert_memo([(REVIEW_MEMO_KEY, Some(MemoValue::new(summary)))]);
                continue;
            }

            ctx.wait_condition(|s| s.pending_audit.is_some() || s.is_closed())
                .await?;
        }

        let (review_id, status, final_summary) = ctx.state(|s| {
            (
                s.detail.review.id.clone(),
                s.detail.review.status,
                s.build_summary(),
            )
        });
        let _ = ctx.upsert_memo([(REVIEW_MEMO_KEY, Some(MemoValue::new(final_summary)))]);
        Ok(ReviewWorkflowOutput { review_id, status })
    }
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
        .cancellation_token(audit_cancel.clone())
        .build();

    let start_res = ctx
        .start_child_workflow(AuditPassWorkflow::run, child_input, opts)
        .await;
    let outcome_res = match start_res {
        Ok(started) => match started.result().await {
            Ok(output) => Ok(output),
            Err(err) if err.as_cancelled().is_some() => Err(ChildRunError::Cancelled),
            Err(err) => Err(ChildRunError::Failed(err.to_string())),
        },
        Err(err) if err.as_cancelled().is_some() => Err(ChildRunError::Cancelled),
        Err(err) => Err(ChildRunError::Failed(err.to_string())),
    };

    ctx.state_mut(|s| {
        s.active_cancel = None;
    });

    let now = system_time_to_utc(ctx.workflow_time());
    match outcome_res {
        Ok(output) => {
            if output.cancelled && ctx.cancellation_token().is_cancelled() {
                return Err(WorkflowTermination::cancelled());
            }
            ctx.state_mut(|s| s.finalize_audit_results(&snapshot_key, output, now));
        }
        Err(ChildRunError::Cancelled) => {
            if ctx.cancellation_token().is_cancelled() {
                return Err(WorkflowTermination::cancelled());
            }
            ctx.state_mut(|s| {
                s.finalize_audit_results(
                    &snapshot_key,
                    AuditPassWorkflowOutput {
                        cancelled: true,
                        ..Default::default()
                    },
                    now,
                )
            });
        }
        Err(ChildRunError::Failed(err)) => {
            ctx.state_mut(|s| s.finalize_audit_error(&err, now));
        }
    }
    Ok(())
}

enum ChildRunError {
    Cancelled,
    Failed(String),
}
