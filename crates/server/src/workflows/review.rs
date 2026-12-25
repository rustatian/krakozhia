//! Long-lived Temporal `ReviewWorkflow` acting as the single source of truth for code reviews.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as StdError;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use futures::future::join_all;
use krakozhia_protocol::audit::{
    ReviewAudit, ReviewAuditDetailResponse, ReviewAuditGraphEdge, ReviewAuditMode,
    ReviewAuditNodeKind, ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus,
    ReviewAuditSummary, ReviewStep, ReviewerScope, SpecialistLens, SynthesizerOutput,
};
use krakozhia_protocol::finding::{
    ReviewFinding, ReviewFindingHumanDecision, ReviewFindingTriageStatus,
};
use krakozhia_protocol::review::{
    Review, ReviewDetail, ReviewRevision, ReviewRevisionInfo, ReviewStatus, ReviewSummary,
    RevisionStatus,
};
use krakozhia_protocol::temporal::{
    AGY_QUEUE, CODEX_QUEUE, CancelAuditInput, CodexReviewInput, ERR_TYPE_AUTH_EXPIRED,
    ERR_TYPE_INVALID_INPUT, GeneralReviewInput, PlanOutcome, PlanReviewInput, PushRevisionInput,
    QUERY_GET_STATE, REVIEW_MEMO_KEY, ReviewActivityContext, ReviewPhase, ReviewWorkflowInput,
    ReviewWorkflowOutput, ReviewWorkflowState, SpecialistReviewInput, StepOutcome,
    SubmitFixPlanInput, SubmitTriageInput, SynthesisOutcome, SynthesizeInput, UPDATE_CANCEL_AUDIT,
    UPDATE_PUSH_REVISION, UPDATE_STATUS, UPDATE_SUBMIT_FIX_PLAN, UPDATE_SUBMIT_TRIAGE,
    UpdateReviewStatusInput, review_workflow_id,
};
use temporalio_common::{MemoValue, RetryPolicy};
use temporalio_macros::{workflow, workflow_methods};
use temporalio_sdk::{
    ActivityCancellationType, ActivityExecutionError, ActivityOptions, SyncWorkflowContext,
    WorkflowCancellationToken, WorkflowContext, WorkflowContextView, WorkflowResult,
    WorkflowTermination,
};

use super::activities::{RemoteAgyActivities, RemoteCodexActivities};

const REVIEWER_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(60);
const REVIEWER_START_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const PLANNER_SYNTH_START_TO_CLOSE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

type BoxErr = Box<dyn StdError + Send + Sync>;

fn val_err(msg: impl Into<String>) -> BoxErr {
    Box::new(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        msg.into(),
    ))
}

fn system_time_to_utc(raw: Option<SystemTime>) -> DateTime<Utc> {
    DateTime::<Utc>::from(raw.unwrap_or(UNIX_EPOCH))
}

#[derive(Debug, Clone)]
struct PendingAuditSpec {
    ctx: ReviewActivityContext,
    scope: ReviewerScope,
    prior_sessions: BTreeMap<String, String>,
}

/// Long-lived workflow owning one code review, its revisions, audits, findings, and triage state.
#[workflow]
pub struct ReviewWorkflow {
    detail: ReviewDetail,
    all_revisions: Vec<ReviewRevision>,
    pending_audit: Option<PendingAuditSpec>,
    active_cancel: Option<WorkflowCancellationToken>,
    cancel_reason: String,
    next_finding_id: i64,
    next_run_id: i64,
    audit_seq: u32,
    temporal_ui_url: String,
    node_sessions: BTreeMap<String, String>,
    file_count: i32,
    added_lines: i32,
    deleted_lines: i32,
}

#[workflow_methods]
impl ReviewWorkflow {
    /// Initializes a new review workflow from Revision 1 input.
    #[init]
    fn new(ctx: &WorkflowContextView, input: ReviewWorkflowInput) -> Self {
        let now = system_time_to_utc(ctx.start_time());
        let review_id = input.review_id.trim().to_string();
        let revision = ReviewRevision {
            review_id: review_id.clone(),
            revision: 1,
            base_sha: input.base_sha.clone(),
            head_sha: input.head_sha.clone(),
            summary_md: input.summary_md.clone(),
            step_summary_md: String::new(),
            impact_md: String::new(),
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
            id: review_id.clone(),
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
                url: String::new(),
                audit_workflow_url: format_wf_url(&input.temporal_ui_url, &review_id),
                agent_online: false,
                review,
                revisions: vec![rev_info],
                revision: revision.clone(),
                files: Vec::new(),
                files_meta: Vec::new(),
                latest_audit: None,
            },
            all_revisions: vec![revision],
            pending_audit: None,
            active_cancel: None,
            cancel_reason: String::new(),
            next_finding_id: 1,
            next_run_id: 1,
            audit_seq: 0,
            temporal_ui_url: input.temporal_ui_url.clone(),
            node_sessions: BTreeMap::new(),
            file_count: input.file_count,
            added_lines: input.added_lines,
            deleted_lines: input.deleted_lines,
        };

        if !input.skip_audit {
            wf.enqueue_audit(
                now,
                ReviewAuditMode::Full,
                0,
                input.reviewer_scope,
                input.snapshot_key,
                None,
                input.bundles_md,
                String::new(),
                input.gate,
            );
        }
        wf
    }

    /// Returns the complete current review state and derived actionable phase.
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
        if matches!(
            self.detail.review.status,
            ReviewStatus::Approved | ReviewStatus::Archived
        ) {
            return Err(val_err("cannot push a revision to a closed review"));
        }
        if self.has_running_audit() {
            return Err(val_err("cannot push a revision while an audit is running"));
        }
        if input.snapshot_key.trim().is_empty() {
            return Err(val_err("snapshot_key is required"));
        }
        Ok(())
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
        let Some(latest) = &self.detail.latest_audit else {
            return Err(val_err("review has no audit to triage"));
        };
        if latest.audit.id != input.audit_id {
            return Err(val_err("audit_id does not match latest audit"));
        }
        if latest.audit.status != ReviewAuditStatus::AwaitingTriage {
            return Err(val_err("audit is not awaiting triage"));
        }
        validate_triage_decisions(&latest.findings, &input.decisions)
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
        let Some(latest) = &self.detail.latest_audit else {
            return Err(val_err("review has no audit for fix plan"));
        };
        if latest.audit.id != input.audit_id {
            return Err(val_err("audit_id does not match latest audit"));
        }
        if latest.audit.status != ReviewAuditStatus::AwaitingHuman {
            return Err(val_err("audit is not awaiting human review"));
        }
        let valid_ids: BTreeSet<i64> = latest
            .findings
            .iter()
            .filter(|f| {
                f.triage_status == ReviewFindingTriageStatus::Confirmed
                    && f.duplicate_of_id.is_none()
            })
            .map(|f| f.id)
            .collect();
        for id in &input.approved_finding_ids {
            if !valid_ids.contains(id) {
                return Err(val_err(format!(
                    "finding {id} is not an eligible confirmed primary finding"
                )));
            }
        }
        Ok(())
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
        if let Some(expected) = input.expected_revision
            && expected != self.detail.review.current_revision
        {
            return Err(val_err(format!(
                "expected revision {expected}, current revision is {}",
                self.detail.review.current_revision
            )));
        }
        if input.status == ReviewStatus::Approved {
            if self.detail.review.status == ReviewStatus::Archived {
                return Err(val_err("archived reviews cannot be approved"));
            }
            if self.detail.revision.status != RevisionStatus::Ready {
                return Err(val_err("revision is not ready for approval"));
            }
            if let Some(latest) = &self.detail.latest_audit
                && matches!(
                    latest.audit.status,
                    ReviewAuditStatus::Queued
                        | ReviewAuditStatus::Reviewing
                        | ReviewAuditStatus::AwaitingTriage
                        | ReviewAuditStatus::FixesApproved
                )
            {
                return Err(val_err(format!(
                    "cannot approve while audit is {}",
                    latest.audit.status.as_str()
                )));
            }
        }
        Ok(())
    }

    /// Transitions review lifecycle status (`Open`, `ChangesRequested`, `Approved`, `Archived`).
    #[update(name = UPDATE_STATUS)]
    pub fn update_status(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: UpdateReviewStatusInput,
    ) -> ReviewWorkflowState {
        let now = system_time_to_utc(ctx.workflow_time());
        if input.status == ReviewStatus::Archived
            && let Some(token) = &self.active_cancel
        {
            self.cancel_reason = "review archived".to_string();
            token.cancel();
        }
        self.detail.review.status = input.status;
        self.detail.review.updated_at = now;
        self.sync_memo_sync(ctx);
        self.snapshot_state()
    }

    /// Cancels an active audit execution inside this review workflow.
    #[update(name = UPDATE_CANCEL_AUDIT)]
    pub fn cancel_audit(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        input: CancelAuditInput,
    ) -> ReviewWorkflowState {
        if let Some(latest) = &self.detail.latest_audit
            && latest.audit.id == input.audit_id
            && !latest.audit.status.is_terminal()
            && let Some(token) = &self.active_cancel
        {
            self.cancel_reason = if input.reason.trim().is_empty() {
                "cancelled".to_string()
            } else {
                input.reason.trim().to_string()
            };
            token.cancel();
        }
        let now = system_time_to_utc(ctx.workflow_time());
        self.detail.review.updated_at = now;
        self.sync_memo_sync(ctx);
        self.snapshot_state()
    }

    /// Drives queued audit passes until the review is approved or archived.
    #[run]
    pub async fn run(ctx: &mut WorkflowContext<Self>) -> WorkflowResult<ReviewWorkflowOutput> {
        let init_summary = ctx.state(|s| s.build_summary());
        let _ = ctx.upsert_memo([(REVIEW_MEMO_KEY, Some(MemoValue::new(init_summary)))]);

        loop {
            let pending = ctx.state_mut(|s| s.pending_audit.take());
            if let Some(spec) = pending {
                let audit_cancel = ctx.cancellation_token().child_token();
                ctx.state_mut(|s| {
                    s.active_cancel = Some(audit_cancel.clone());
                    s.cancel_reason.clear();
                });

                let ops = TemporalReviewOps {
                    ctx,
                    audit_cancel: audit_cancel.clone(),
                };
                run_audit_pass(&ops, &spec).await?;

                ctx.state_mut(|s| {
                    s.active_cancel = None;
                });
                let summary = ctx.state(|s| s.build_summary());
                let _ = ctx.upsert_memo([(REVIEW_MEMO_KEY, Some(MemoValue::new(summary)))]);
                continue;
            }

            if ctx.state(|s| {
                matches!(
                    s.detail.review.status,
                    ReviewStatus::Approved | ReviewStatus::Archived
                )
            }) {
                break;
            }

            ctx.wait_condition(|s| {
                s.pending_audit.is_some()
                    || matches!(
                        s.detail.review.status,
                        ReviewStatus::Approved | ReviewStatus::Archived
                    )
            })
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

impl ReviewWorkflow {
    fn sync_memo_sync(&self, ctx: &mut SyncWorkflowContext<Self>) {
        let summary = self.build_summary();
        let _ = ctx.upsert_memo([(REVIEW_MEMO_KEY, Some(MemoValue::new(summary)))]);
    }

    fn build_summary(&self) -> ReviewSummary {
        let audit_summary = self.detail.latest_audit.as_ref().map(|detail| {
            let mut total_reviewers = 0i32;
            let mut done_reviewers = 0i32;
            let mut failed_reviewers = 0i32;
            for run in &detail.runs {
                if matches!(
                    run.node_kind,
                    ReviewAuditNodeKind::Reviewer | ReviewAuditNodeKind::Specialist
                ) {
                    total_reviewers += 1;
                    if run.status.is_terminal() {
                        done_reviewers += 1;
                    }
                    if run.status == ReviewAuditRunStatus::Failed {
                        failed_reviewers += 1;
                    }
                }
            }
            let mut total_findings = 0i32;
            let mut confirmed_count = 0i32;
            let mut dismissed_count = 0i32;
            let mut approved_fix_count = 0i32;
            let mut fixed_count = 0i32;
            for f in &detail.findings {
                if f.duplicate_of_id.is_none() {
                    total_findings += 1;
                }
                match f.triage_status {
                    ReviewFindingTriageStatus::Confirmed => confirmed_count += 1,
                    ReviewFindingTriageStatus::Dismissed => dismissed_count += 1,
                    ReviewFindingTriageStatus::Pending => {}
                }
                if f.human_decision == ReviewFindingHumanDecision::Approved {
                    approved_fix_count += 1;
                }
                if f.fixed_in_revision > 0 {
                    fixed_count += 1;
                }
            }
            ReviewAuditSummary {
                audit_id: detail.audit.id.clone(),
                revision: detail.audit.revision,
                status: detail.audit.status,
                total_reviewers,
                done_reviewers,
                failed_reviewers,
                total_findings,
                confirmed_count,
                dismissed_count,
                approved_fix_count,
                fixed_count,
            }
        });

        ReviewSummary {
            url: self.detail.url.clone(),
            review: self.detail.review.clone(),
            file_count: self.file_count,
            added_lines: self.added_lines,
            deleted_lines: self.deleted_lines,
            latest_revision_status: self.detail.revision.status,
            audit_summary,
        }
    }

    fn derive_phase(&self) -> ReviewPhase {
        match self.detail.review.status {
            ReviewStatus::Approved => return ReviewPhase::Approved,
            ReviewStatus::Archived => return ReviewPhase::Archived,
            _ => {}
        }
        match self.detail.latest_audit.as_ref().map(|a| a.audit.status) {
            Some(ReviewAuditStatus::Queued | ReviewAuditStatus::Reviewing) => {
                ReviewPhase::Reviewing
            }
            Some(ReviewAuditStatus::AwaitingTriage) => ReviewPhase::AwaitingTriage,
            Some(ReviewAuditStatus::FixesApproved) => ReviewPhase::FixesApproved,
            Some(ReviewAuditStatus::Failed) => ReviewPhase::Failed,
            _ => ReviewPhase::AwaitingHuman,
        }
    }

    fn snapshot_state(&self) -> ReviewWorkflowState {
        ReviewWorkflowState {
            detail: self.detail.clone(),
            phase: self.derive_phase(),
        }
    }

    fn has_running_audit(&self) -> bool {
        self.pending_audit.is_some()
            || self.detail.latest_audit.as_ref().is_some_and(|a| {
                matches!(
                    a.audit.status,
                    ReviewAuditStatus::Queued | ReviewAuditStatus::Reviewing
                )
            })
    }

    #[expect(clippy::too_many_arguments)]
    fn enqueue_audit(
        &mut self,
        now: DateTime<Utc>,
        mode: ReviewAuditMode,
        base_revision: i32,
        scope: ReviewerScope,
        snapshot_key: String,
        base_snapshot_key: Option<String>,
        bundles_md: String,
        prior_triage_md: String,
        gate: krakozhia_protocol::temporal::AuditManifestGate,
    ) {
        self.audit_seq += 1;
        let audit_id = format!("{}-a{}", self.detail.review.id, self.audit_seq);
        let audit = ReviewAudit {
            id: audit_id.clone(),
            review_id: self.detail.review.id.clone(),
            revision: self.detail.review.current_revision,
            mode,
            base_revision,
            reviewer_scope: scope,
            workflow_id: review_workflow_id(&self.detail.review.id),
            workflow_run_id: String::new(),
            status: ReviewAuditStatus::Reviewing,
            triage_summary_md: String::new(),
            error_message: String::new(),
            graph_edges: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        self.detail.latest_audit = Some(ReviewAuditDetailResponse {
            audit,
            runs: Vec::new(),
            findings: Vec::new(),
            workflow_url: format_wf_url(&self.temporal_ui_url, &self.detail.review.id),
        });

        let ctx = ReviewActivityContext {
            review_id: self.detail.review.id.clone(),
            audit_id,
            title: self.detail.review.title.clone(),
            project: self.detail.review.project.clone(),
            repo_full_name: self.detail.review.repo_full_name.clone(),
            branch: self.detail.review.branch.clone(),
            base_ref: self.detail.review.base_ref.clone(),
            base_sha: self.detail.revision.base_sha.clone(),
            revision: self.detail.review.current_revision,
            mode,
            base_revision,
            snapshot_key,
            base_snapshot_key,
            design_doc_md: self.detail.review.design_doc_md.clone(),
            summary_md: self.detail.revision.summary_md.clone(),
            step_summary_md: self.detail.revision.step_summary_md.clone(),
            tests: self.detail.revision.tests.clone(),
            bundles_md,
            prior_triage_md,
            gate,
        };
        self.pending_audit = Some(PendingAuditSpec {
            ctx,
            scope,
            prior_sessions: self.node_sessions.clone(),
        });
    }

    fn apply_push_revision(&mut self, now: DateTime<Utc>, input: PushRevisionInput) {
        let fixed_set: BTreeSet<i64> = input.fixed_finding_ids.iter().copied().collect();
        let next_rev = self.detail.review.current_revision + 1;
        let prior_audit = self.detail.latest_audit.clone();
        let prior_triage_md = prior_audit
            .as_ref()
            .map(render_prior_triage_summary)
            .unwrap_or_default();
        let base_revision = prior_audit
            .as_ref()
            .map_or(self.detail.review.current_revision, |a| a.audit.revision);

        if let Some(latest) = &mut self.detail.latest_audit
            && !fixed_set.is_empty()
        {
            for finding in &mut latest.findings {
                if fixed_set.contains(&finding.id) {
                    finding.fixed_in_revision = next_rev;
                }
            }
        }

        if !input.title.trim().is_empty() {
            self.detail.review.title = input.title.trim().to_string();
        }
        if !input.design_doc_md.trim().is_empty() {
            self.detail.review.design_doc_md = input.design_doc_md;
        }
        self.detail.review.current_revision = next_rev;
        self.detail.review.status = ReviewStatus::Open;
        self.detail.review.updated_at = now;
        self.file_count = input.file_count;
        self.added_lines = input.added_lines;
        self.deleted_lines = input.deleted_lines;

        let revision = ReviewRevision {
            review_id: self.detail.review.id.clone(),
            revision: next_rev,
            base_sha: input.base_sha,
            head_sha: input.head_sha.clone(),
            summary_md: input.summary_md,
            step_summary_md: input.step_summary_md.clone(),
            impact_md: String::new(),
            tests: input.tests,
            snapshot_origin: input.snapshot_origin,
            status: RevisionStatus::Ready,
            source_agent: input.source_agent.clone(),
            created_at: now,
        };
        self.detail.revisions.push(ReviewRevisionInfo {
            revision: next_rev,
            head_sha: input.head_sha,
            step_summary_md: input.step_summary_md,
            status: RevisionStatus::Ready,
            source_agent: input.source_agent,
            created_at: now,
        });
        self.detail.revision = revision.clone();
        self.all_revisions.push(revision);

        if !input.skip_audit {
            let mode = if base_revision > 0 && base_revision < next_rev {
                ReviewAuditMode::Delta
            } else {
                ReviewAuditMode::Full
            };
            self.enqueue_audit(
                now,
                mode,
                if mode == ReviewAuditMode::Delta {
                    base_revision
                } else {
                    0
                },
                input.reviewer_scope,
                input.snapshot_key,
                None,
                input.bundles_md,
                prior_triage_md,
                input.gate,
            );
        }
    }

    fn apply_submit_triage(&mut self, now: DateTime<Utc>, input: SubmitTriageInput) {
        let Some(latest) = &mut self.detail.latest_audit else {
            return;
        };
        let decision_map: BTreeMap<i64, _> = input
            .decisions
            .into_iter()
            .map(|d| (d.finding_id, d))
            .collect();
        for finding in &mut latest.findings {
            if let Some(dec) = decision_map.get(&finding.id) {
                finding.triage_status = dec.triage_status;
                if let Some(likelihood) = dec.likelihood {
                    finding.likelihood = likelihood;
                }
                if dec.duplicate_of_id.is_some() {
                    finding.duplicate_of_id = dec.duplicate_of_id;
                }
                if !dec.main_agent_note.trim().is_empty() {
                    finding.main_agent_note = dec.main_agent_note.trim().to_string();
                }
                finding.updated_at = now;
            }
        }
        latest.audit.triage_summary_md = input.summary_md.trim().to_string();
        latest.audit.status = ReviewAuditStatus::AwaitingHuman;
        latest.audit.updated_at = now;
        self.detail.review.updated_at = now;
    }

    fn apply_submit_fix_plan(&mut self, now: DateTime<Utc>, input: SubmitFixPlanInput) {
        let Some(latest) = &mut self.detail.latest_audit else {
            return;
        };
        let approved: BTreeSet<i64> = input.approved_finding_ids.into_iter().collect();
        let mut any_approved = false;
        for finding in &mut latest.findings {
            if finding.triage_status == ReviewFindingTriageStatus::Confirmed
                && finding.duplicate_of_id.is_none()
            {
                if approved.contains(&finding.id) {
                    finding.human_decision = ReviewFindingHumanDecision::Approved;
                    any_approved = true;
                } else {
                    finding.human_decision = ReviewFindingHumanDecision::Rejected;
                }
                finding.updated_at = now;
            }
        }
        latest.audit.status = if any_approved {
            ReviewAuditStatus::FixesApproved
        } else {
            ReviewAuditStatus::Completed
        };
        latest.audit.updated_at = now;
        self.detail.review.updated_at = now;
    }

    fn upsert_run(&mut self, step: ReviewStep, now: DateTime<Utc>) -> &mut ReviewAuditRun {
        let audit_id = self
            .detail
            .latest_audit
            .as_ref()
            .map(|a| a.audit.id.clone())
            .unwrap_or_default();
        let runs = &mut self
            .detail
            .latest_audit
            .as_mut()
            .expect("audit initialized")
            .runs;
        if let Some(idx) = runs.iter().position(|r| r.node_key == step.node_key()) {
            return &mut runs[idx];
        }
        let id = self.next_run_id;
        self.next_run_id += 1;
        runs.push(ReviewAuditRun::queued(id, &audit_id, step, now));
        runs.last_mut().expect("just pushed run")
    }

    fn set_run_running(&mut self, step: ReviewStep, stage: &str, now: DateTime<Utc>) {
        if self.detail.latest_audit.is_none() {
            return;
        }
        let run = self.upsert_run(step, now);
        run.status = ReviewAuditRunStatus::Running;
        run.stage_message = stage.to_string();
        run.started_at.get_or_insert(now);
        run.updated_at = now;
    }

    fn record_step_outcome(&mut self, outcome: &StepOutcome, now: DateTime<Utc>) {
        match outcome {
            StepOutcome::Succeeded {
                step,
                summary_md,
                findings,
                session_id,
                started_at,
                finished_at,
            } => {
                if !session_id.is_empty() {
                    self.node_sessions
                        .insert(step.node_key().to_string(), session_id.clone());
                }
                if self.detail.latest_audit.is_none() {
                    return;
                }
                let run = self.upsert_run(*step, now);
                run.status = ReviewAuditRunStatus::Completed;
                run.stage_message = "Completed".to_string();
                run.summary_md = summary_md.clone();
                run.raw_finding_count = i32::try_from(findings.len()).unwrap_or(i32::MAX);
                run.session_id = session_id.clone();
                run.started_at = (*started_at).or(run.started_at);
                run.finished_at = (*finished_at).or(Some(now));
                run.updated_at = now;
            }
            StepOutcome::Failed {
                step,
                error,
                session_id,
                started_at,
                finished_at,
            } => {
                if !session_id.is_empty() {
                    self.node_sessions
                        .insert(step.node_key().to_string(), session_id.clone());
                }
                if self.detail.latest_audit.is_none() {
                    return;
                }
                let run = self.upsert_run(*step, now);
                run.status = ReviewAuditRunStatus::Failed;
                run.stage_message = "Failed".to_string();
                run.error_message = error.clone();
                run.session_id = session_id.clone();
                run.started_at = (*started_at).or(run.started_at);
                run.finished_at = (*finished_at).or(Some(now));
                run.updated_at = now;
            }
        }
    }

    fn record_plan_outcome(&mut self, plan: &PlanOutcome, now: DateTime<Utc>) {
        if !plan.session_id.is_empty() {
            self.node_sessions.insert(
                ReviewStep::Planner.node_key().to_string(),
                plan.session_id.clone(),
            );
        }
        if self.detail.latest_audit.is_none() {
            return;
        }
        let planner_run = self.upsert_run(ReviewStep::Planner, now);
        planner_run.status = ReviewAuditRunStatus::Completed;
        planner_run.stage_message = if plan.used_fallback {
            "Fallback plan".to_string()
        } else {
            "Completed".to_string()
        };
        planner_run.summary_md = plan.summary.clone();
        planner_run.error_message = plan.error_message.clone();
        planner_run.session_id = plan.session_id.clone();
        planner_run.started_at = plan.started_at.or(planner_run.started_at);
        planner_run.finished_at = plan.finished_at.or(Some(now));
        planner_run.updated_at = now;

        for sk in &plan.skipped {
            let run = self.upsert_run(sk.lens.to_step(), now);
            run.status = ReviewAuditRunStatus::Skipped;
            run.skip_reason = sk.reason.clone();
            run.stage_message = "Skipped".to_string();
            run.updated_at = now;
        }
        for sp in &plan.steps {
            let step = sp.lens.to_step();
            let run = self.upsert_run(step, now);
            run.target_bundles = sp.target_bundles.clone();
            run.assigned_skills = sp.assigned_skills.clone();
            run.focus_md = sp
                .focus_bullets
                .iter()
                .map(|b| format!("- {b}"))
                .collect::<Vec<_>>()
                .join("\n");
            run.updated_at = now;
        }
    }

    fn record_synth_outcome(&mut self, outcome: &SynthesisOutcome, now: DateTime<Utc>) {
        if self.detail.latest_audit.is_none() {
            return;
        }
        let run = self.upsert_run(ReviewStep::Synthesizer, now);
        match outcome {
            SynthesisOutcome::Succeeded {
                output,
                session_id,
                started_at,
                finished_at,
            } => {
                run.status = ReviewAuditRunStatus::Completed;
                run.stage_message = "Completed".to_string();
                run.summary_md = output.summary_md.clone();
                run.session_id = session_id.clone();
                run.started_at = (*started_at).or(run.started_at);
                run.finished_at = (*finished_at).or(Some(now));
            }
            SynthesisOutcome::Failed {
                error,
                session_id,
                started_at,
                finished_at,
            } => {
                run.status = ReviewAuditRunStatus::Failed;
                run.stage_message = "Failed".to_string();
                run.error_message = error.clone();
                run.session_id = session_id.clone();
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
    }

    fn finalize_audit_results(
        &mut self,
        steps: &[StepOutcome],
        synthesis: Option<&SynthesisOutcome>,
        cancelled: bool,
        now: DateTime<Utc>,
    ) {
        let mut all_findings = Vec::new();
        let review_id = self.detail.review.id.clone();
        let revision = self.detail.review.current_revision;
        let audit_id = self
            .detail
            .latest_audit
            .as_ref()
            .map(|a| a.audit.id.clone())
            .unwrap_or_default();

        let mut any_failed = false;
        let mut any_succeeded = false;
        for outcome in steps {
            match outcome {
                StepOutcome::Succeeded { step, findings, .. } => {
                    any_succeeded = true;
                    for vf in findings {
                        let id = self.next_finding_id;
                        self.next_finding_id += 1;
                        all_findings.push(ReviewFinding {
                            id,
                            audit_id: audit_id.clone(),
                            review_id: review_id.clone(),
                            revision,
                            reviewer: step.reviewer().to_string(),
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
                StepOutcome::Failed { .. } => any_failed = true,
            }
        }

        if let Some(SynthesisOutcome::Succeeded { output, .. }) = synthesis {
            apply_synthesis_output(&mut all_findings, output, now);
        }

        if let Some(latest) = &mut self.detail.latest_audit {
            latest.findings = all_findings;
            latest.audit.graph_edges = build_graph_edges(&latest.runs);
            latest.audit.updated_at = now;
            if cancelled {
                latest.audit.status = ReviewAuditStatus::Cancelled;
                latest.audit.error_message = self.cancel_reason.clone();
            } else if any_failed && !any_succeeded {
                latest.audit.status = ReviewAuditStatus::Failed;
                latest.audit.error_message = "all reviewer steps failed".to_string();
            } else if latest.findings.iter().any(|f| {
                f.duplicate_of_id.is_none() && f.triage_status == ReviewFindingTriageStatus::Pending
            }) {
                latest.audit.status = ReviewAuditStatus::AwaitingTriage;
            } else {
                latest.audit.status = ReviewAuditStatus::AwaitingHuman;
            }
        }
        self.detail.review.updated_at = now;
    }

    fn assemble_findings_for_synth(
        &self,
        steps: &[StepOutcome],
        now: DateTime<Utc>,
    ) -> Vec<ReviewFinding> {
        let mut next_id = self.next_finding_id;
        let review_id = &self.detail.review.id;
        let revision = self.detail.review.current_revision;
        let audit_id = self
            .detail
            .latest_audit
            .as_ref()
            .map(|a| a.audit.id.as_str())
            .unwrap_or_default();
        let mut out = Vec::new();
        for outcome in steps {
            if let StepOutcome::Succeeded { step, findings, .. } = outcome {
                for vf in findings {
                    let id = next_id;
                    next_id += 1;
                    out.push(ReviewFinding {
                        id,
                        audit_id: audit_id.to_string(),
                        review_id: review_id.clone(),
                        revision,
                        reviewer: step.reviewer().to_string(),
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
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReviewOpError {
    Cancelled,
    Failed(String),
}

trait ReviewOps {
    async fn codex_review(&self, input: CodexReviewInput) -> Result<StepOutcome, ReviewOpError>;
    async fn plan_review(&self, input: PlanReviewInput) -> Result<PlanOutcome, ReviewOpError>;
    async fn review_general(&self, input: GeneralReviewInput)
    -> Result<StepOutcome, ReviewOpError>;
    async fn review_specialist(
        &self,
        lens: SpecialistLens,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ReviewOpError>;
    async fn synthesize_findings(
        &self,
        input: SynthesizeInput,
    ) -> Result<SynthesisOutcome, ReviewOpError>;
    fn is_audit_cancelled(&self) -> bool;
    fn now(&self) -> DateTime<Utc>;
    fn with_state_mut<R>(&self, f: impl FnOnce(&mut ReviewWorkflow) -> R) -> R;
    fn sync_memo(&self);
}

struct TemporalReviewOps<'a, W> {
    ctx: &'a WorkflowContext<W>,
    audit_cancel: WorkflowCancellationToken,
}

impl<'a, W> TemporalReviewOps<'a, W> {
    fn map_err(&self, err: ActivityExecutionError) -> ReviewOpError {
        if self.audit_cancel.is_cancelled()
            || self.ctx.cancellation_token().is_cancelled()
            || err.as_cancelled().is_some()
        {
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

fn reviewer_activity_options(queue: &str, token: WorkflowCancellationToken) -> ActivityOptions {
    ActivityOptions::with_start_to_close_timeout(REVIEWER_START_TO_CLOSE_TIMEOUT)
        .task_queue(queue.to_string())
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
    ActivityOptions::with_start_to_close_timeout(PLANNER_SYNTH_START_TO_CLOSE_TIMEOUT)
        .task_queue(AGY_QUEUE.to_string())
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

impl ReviewOps for TemporalReviewOps<'_, ReviewWorkflow> {
    async fn codex_review(&self, input: CodexReviewInput) -> Result<StepOutcome, ReviewOpError> {
        self.ctx
            .execute_activity(
                RemoteCodexActivities::codex_review,
                input,
                reviewer_activity_options(CODEX_QUEUE, self.audit_cancel.clone()),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn plan_review(&self, input: PlanReviewInput) -> Result<PlanOutcome, ReviewOpError> {
        self.ctx
            .execute_activity(
                RemoteAgyActivities::plan_review,
                input,
                planner_or_synth_activity_options(self.audit_cancel.clone()),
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
                reviewer_activity_options(AGY_QUEUE, self.audit_cancel.clone()),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    async fn review_specialist(
        &self,
        lens: SpecialistLens,
        input: SpecialistReviewInput,
    ) -> Result<StepOutcome, ReviewOpError> {
        let opts = reviewer_activity_options(AGY_QUEUE, self.audit_cancel.clone());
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
                planner_or_synth_activity_options(self.audit_cancel.clone()),
            )
            .await
            .map_err(|err| self.map_err(err))
    }

    fn is_audit_cancelled(&self) -> bool {
        self.audit_cancel.is_cancelled()
    }

    fn now(&self) -> DateTime<Utc> {
        system_time_to_utc(self.ctx.workflow_time())
    }

    fn with_state_mut<R>(&self, f: impl FnOnce(&mut ReviewWorkflow) -> R) -> R {
        self.ctx.state_mut(f)
    }

    fn sync_memo(&self) {
        let summary = self.ctx.state(|s| s.build_summary());
        let _ = self
            .ctx
            .upsert_memo([(REVIEW_MEMO_KEY, Some(MemoValue::new(summary)))]);
    }
}

async fn run_audit_pass<O: ReviewOps>(ops: &O, spec: &PendingAuditSpec) -> WorkflowResult<()> {
    let scope = spec.scope;
    let ctx = &spec.ctx;

    let codex_fut = async {
        if !scope.includes_codex() {
            return Ok::<Option<StepOutcome>, ReviewOpError>(None);
        }
        let now = ops.now();
        ops.with_state_mut(|s| s.set_run_running(ReviewStep::Codex, "Running Codex review", now));
        let prior = spec
            .prior_sessions
            .get(ReviewStep::Codex.node_key())
            .cloned()
            .unwrap_or_default();
        let res = ops
            .codex_review(CodexReviewInput {
                ctx: ctx.clone(),
                prior_session_id: prior,
            })
            .await;
        let outcome = unwrap_step_result(ReviewStep::Codex, res)?;
        let done_at = ops.now();
        ops.with_state_mut(|s| s.record_step_outcome(&outcome, done_at));
        ops.sync_memo();
        Ok(Some(outcome))
    };

    let agy_fut = async {
        if !scope.includes_agy() {
            return Ok::<Vec<StepOutcome>, ReviewOpError>(Vec::new());
        }
        if ctx.gate.tiny_diff {
            return run_general_step(ops, ctx, &spec.prior_sessions)
                .await
                .map(|o| vec![o]);
        }

        let plan_start = ops.now();
        ops.with_state_mut(|s| {
            s.set_run_running(ReviewStep::Planner, "Planning specialist graph", plan_start)
        });
        let plan = match ops.plan_review(PlanReviewInput { ctx: ctx.clone() }).await {
            Ok(plan) => plan,
            Err(ReviewOpError::Cancelled) => return Err(ReviewOpError::Cancelled),
            Err(ReviewOpError::Failed(error)) => {
                let failed = StepOutcome::Failed {
                    step: ReviewStep::Planner,
                    error,
                    session_id: String::new(),
                    started_at: None,
                    finished_at: None,
                };
                let failed_at = ops.now();
                ops.with_state_mut(|s| s.record_step_outcome(&failed, failed_at));
                ops.sync_memo();
                return Ok(vec![failed]);
            }
        };
        let plan_done = ops.now();
        ops.with_state_mut(|s| s.record_plan_outcome(&plan, plan_done));
        ops.sync_memo();

        if plan.steps.is_empty() {
            return run_general_step(ops, ctx, &spec.prior_sessions)
                .await
                .map(|o| vec![o]);
        }

        let futs = plan.steps.iter().map(|sp| async {
            let step = sp.lens.to_step();
            let st_at = ops.now();
            ops.with_state_mut(|s| s.set_run_running(step, "Running", st_at));
            let prior = spec
                .prior_sessions
                .get(step.node_key())
                .cloned()
                .unwrap_or_default();
            let res = ops
                .review_specialist(
                    sp.lens,
                    SpecialistReviewInput {
                        ctx: ctx.clone(),
                        focus_bullets: sp.focus_bullets.clone(),
                        target_bundles: sp.target_bundles.clone(),
                        assigned_skills: sp.assigned_skills.clone(),
                        prior_session_id: prior,
                    },
                )
                .await;
            let outcome = unwrap_step_result(step, res)?;
            let done_at = ops.now();
            ops.with_state_mut(|s| s.record_step_outcome(&outcome, done_at));
            ops.sync_memo();
            Ok::<StepOutcome, ReviewOpError>(outcome)
        });
        let joined = join_all(futs).await;
        let mut outcomes = Vec::with_capacity(joined.len());
        for res in joined {
            outcomes.push(res?);
        }
        Ok(outcomes)
    };

    let (codex_res, agy_res) = futures::join!(codex_fut, agy_fut);
    let cancelled = ops.is_audit_cancelled()
        || matches!(codex_res, Err(ReviewOpError::Cancelled))
        || matches!(agy_res, Err(ReviewOpError::Cancelled));

    let mut steps = Vec::new();
    if let Ok(Some(codex)) = codex_res {
        steps.push(codex);
    }
    if let Ok(agy_outcomes) = agy_res {
        steps.extend(agy_outcomes);
    }

    let synthesis = if cancelled || !scope.includes_agy() {
        None
    } else {
        let now = ops.now();
        let assembled = ops.with_state_mut(|s| s.assemble_findings_for_synth(&steps, now));
        if assembled.is_empty() {
            let skipped = SynthesisOutcome::Skipped {
                reason: "no findings to synthesize".to_string(),
            };
            ops.with_state_mut(|s| s.record_synth_outcome(&skipped, now));
            Some(skipped)
        } else {
            let synth_start = ops.now();
            ops.with_state_mut(|s| {
                s.set_run_running(
                    ReviewStep::Synthesizer,
                    "Synthesizing findings",
                    synth_start,
                )
            });
            let synth = match ops
                .synthesize_findings(SynthesizeInput {
                    ctx: ctx.clone(),
                    findings: assembled,
                })
                .await
            {
                Ok(out) => out,
                Err(ReviewOpError::Cancelled) => {
                    let end = ops.now();
                    ops.with_state_mut(|s| s.finalize_audit_results(&steps, None, true, end));
                    return Ok(());
                }
                Err(ReviewOpError::Failed(error)) => SynthesisOutcome::Failed {
                    error,
                    session_id: String::new(),
                    started_at: None,
                    finished_at: None,
                },
            };
            let synth_end = ops.now();
            ops.with_state_mut(|s| s.record_synth_outcome(&synth, synth_end));
            Some(synth)
        }
    };

    if cancelled && !ops.is_audit_cancelled() {
        return Err(WorkflowTermination::cancelled());
    }
    let finish_at = ops.now();
    ops.with_state_mut(|s| {
        s.finalize_audit_results(&steps, synthesis.as_ref(), cancelled, finish_at)
    });
    Ok(())
}

async fn run_general_step<O: ReviewOps>(
    ops: &O,
    ctx: &ReviewActivityContext,
    prior_sessions: &BTreeMap<String, String>,
) -> Result<StepOutcome, ReviewOpError> {
    let start = ops.now();
    ops.with_state_mut(|s| {
        s.set_run_running(ReviewStep::General, "Running Agy general review", start)
    });
    let prior = prior_sessions
        .get(ReviewStep::General.node_key())
        .cloned()
        .unwrap_or_default();
    let res = ops
        .review_general(GeneralReviewInput {
            ctx: ctx.clone(),
            prior_session_id: prior,
        })
        .await;
    let outcome = unwrap_step_result(ReviewStep::General, res)?;
    let end = ops.now();
    ops.with_state_mut(|s| s.record_step_outcome(&outcome, end));
    ops.sync_memo();
    Ok(outcome)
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

fn validate_triage_decisions(
    findings: &[ReviewFinding],
    decisions: &[krakozhia_protocol::audit::TriageDecisionInput],
) -> Result<(), BoxErr> {
    let ids: BTreeSet<i64> = findings.iter().map(|f| f.id).collect();
    let mut dup_target: BTreeMap<i64, i64> = findings
        .iter()
        .filter_map(|f| f.duplicate_of_id.map(|dup| (f.id, dup)))
        .collect();
    for dec in decisions {
        if !ids.contains(&dec.finding_id) {
            return Err(val_err(format!("finding {} not found", dec.finding_id)));
        }
        if let Some(dup_id) = dec.duplicate_of_id {
            if dup_id == dec.finding_id {
                return Err(val_err(format!(
                    "finding {} cannot duplicate itself",
                    dec.finding_id
                )));
            }
            if !ids.contains(&dup_id) {
                return Err(val_err(format!("duplicate target {dup_id} not found")));
            }
            dup_target.insert(dec.finding_id, dup_id);
        }
    }
    for (&fid, &target) in &dup_target {
        if dup_target.contains_key(&target) {
            return Err(val_err(format!(
                "duplicate chain detected: {fid} -> {target}"
            )));
        }
    }
    Ok(())
}

fn apply_synthesis_output(
    findings: &mut [ReviewFinding],
    output: &SynthesizerOutput,
    now: DateTime<Utc>,
) {
    let id_set: BTreeSet<i64> = findings.iter().map(|f| f.id).collect();
    for cluster in &output.clusters {
        if !id_set.contains(&cluster.canonical_finding_id) {
            continue;
        }
        if let Some(canon) = findings
            .iter_mut()
            .find(|f| f.id == cluster.canonical_finding_id)
        {
            for node in &cluster.found_by_nodes {
                if !canon.found_by_nodes.contains(node) {
                    canon.found_by_nodes.push(node.clone());
                }
            }
            canon.updated_at = now;
        }
        for &dup_id in &cluster.duplicate_ids {
            if dup_id == cluster.canonical_finding_id {
                continue;
            }
            if let Some(dup) = findings.iter_mut().find(|f| f.id == dup_id) {
                dup.duplicate_of_id = Some(cluster.canonical_finding_id);
                dup.updated_at = now;
            }
        }
    }
    for dismissal in &output.dismissals {
        if let Some(item) = findings.iter_mut().find(|f| f.id == dismissal.finding_id) {
            item.triage_status = ReviewFindingTriageStatus::Dismissed;
            if item.main_agent_note.is_empty() {
                item.main_agent_note = dismissal.reason.trim().to_string();
            }
            item.updated_at = now;
        }
    }
}

fn build_graph_edges(runs: &[ReviewAuditRun]) -> Vec<ReviewAuditGraphEdge> {
    let has_planner = runs
        .iter()
        .any(|r| r.node_kind == ReviewAuditNodeKind::Planner);
    let has_synth = runs
        .iter()
        .any(|r| r.node_kind == ReviewAuditNodeKind::Synthesizer);
    let mut edges = Vec::new();
    for run in runs {
        if has_planner && run.node_kind == ReviewAuditNodeKind::Specialist {
            edges.push(ReviewAuditGraphEdge {
                from_node: ReviewStep::Planner.node_key().to_string(),
                to_node: run.node_key.clone(),
                label: if run.status == ReviewAuditRunStatus::Skipped {
                    "skipped".to_string()
                } else {
                    String::new()
                },
                style: if run.status == ReviewAuditRunStatus::Skipped {
                    "dashed".to_string()
                } else {
                    "solid".to_string()
                },
            });
        }
        if has_synth
            && matches!(
                run.node_kind,
                ReviewAuditNodeKind::Reviewer | ReviewAuditNodeKind::Specialist
            )
            && run.status != ReviewAuditRunStatus::Skipped
        {
            edges.push(ReviewAuditGraphEdge {
                from_node: run.node_key.clone(),
                to_node: ReviewStep::Synthesizer.node_key().to_string(),
                label: String::new(),
                style: "solid".to_string(),
            });
        }
    }
    edges
}

fn format_wf_url(base: &str, review_id: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!(
            "{trimmed}/namespaces/default/workflows/{}",
            review_workflow_id(review_id)
        )
    }
}

fn render_prior_triage_summary(prior: &ReviewAuditDetailResponse) -> String {
    let mut out = format!(
        "# Prior Revision {} Audit Triage ({})\n",
        prior.audit.revision, prior.audit.id
    );
    for f in &prior.findings {
        out.push_str(&format!(
            "- #{} [{}] {} ({})\n",
            f.id,
            f.triage_status.as_str(),
            f.title,
            f.main_agent_note
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use krakozhia_protocol::audit::TriageDecisionInput;
    use krakozhia_protocol::finding::{
        ReviewFindingCategory, ReviewFindingLikelihood, ReviewFindingSeverity, ReviewFindingSide,
    };
    use krakozhia_protocol::temporal::VerifiedFinding;

    use super::*;

    struct FakeOps {
        wf: RefCell<ReviewWorkflow>,
        now: DateTime<Utc>,
        findings_to_emit: Vec<VerifiedFinding>,
        cancelled: bool,
        fail_planner: Option<String>,
    }

    impl ReviewOps for FakeOps {
        async fn codex_review(
            &self,
            _input: CodexReviewInput,
        ) -> Result<StepOutcome, ReviewOpError> {
            Ok(StepOutcome::Succeeded {
                step: ReviewStep::Codex,
                summary_md: "ok".to_string(),
                findings: self.findings_to_emit.clone(),
                session_id: "cx-1".to_string(),
                started_at: Some(self.now),
                finished_at: Some(self.now),
            })
        }

        async fn plan_review(&self, _input: PlanReviewInput) -> Result<PlanOutcome, ReviewOpError> {
            if let Some(err) = &self.fail_planner {
                return Err(ReviewOpError::Failed(err.clone()));
            }
            Ok(PlanOutcome::default())
        }

        async fn review_general(
            &self,
            _input: GeneralReviewInput,
        ) -> Result<StepOutcome, ReviewOpError> {
            Ok(StepOutcome::Succeeded {
                step: ReviewStep::General,
                summary_md: "ok".to_string(),
                findings: Vec::new(),
                session_id: "ag-1".to_string(),
                started_at: Some(self.now),
                finished_at: Some(self.now),
            })
        }

        async fn review_specialist(
            &self,
            lens: SpecialistLens,
            _input: SpecialistReviewInput,
        ) -> Result<StepOutcome, ReviewOpError> {
            Ok(StepOutcome::Succeeded {
                step: lens.to_step(),
                summary_md: "ok".to_string(),
                findings: Vec::new(),
                session_id: "sp-1".to_string(),
                started_at: Some(self.now),
                finished_at: Some(self.now),
            })
        }

        async fn synthesize_findings(
            &self,
            _input: SynthesizeInput,
        ) -> Result<SynthesisOutcome, ReviewOpError> {
            Ok(SynthesisOutcome::Succeeded {
                output: SynthesizerOutput {
                    summary_md: "clean".to_string(),
                    clusters: Vec::new(),
                    dismissals: Vec::new(),
                },
                session_id: "sy-1".to_string(),
                started_at: Some(self.now),
                finished_at: Some(self.now),
            })
        }

        fn is_audit_cancelled(&self) -> bool {
            self.cancelled
        }

        fn now(&self) -> DateTime<Utc> {
            self.now
        }

        fn with_state_mut<R>(&self, f: impl FnOnce(&mut ReviewWorkflow) -> R) -> R {
            f(&mut self.wf.borrow_mut())
        }

        fn sync_memo(&self) {}
    }

    fn base_wf(now: DateTime<Utc>, skip_audit: bool) -> ReviewWorkflow {
        let input = ReviewWorkflowInput {
            review_id: "rev1".to_string(),
            project: "krakozhia".to_string(),
            title: "Test".to_string(),
            snapshot_key: "reviews/rev1/rev-1.tar.zst".to_string(),
            reviewer_scope: ReviewerScope::Both,
            skip_audit,
            ..Default::default()
        };
        let rev = ReviewRevision {
            review_id: "rev1".to_string(),
            revision: 1,
            status: RevisionStatus::Ready,
            created_at: now,
            ..Default::default()
        };
        let mut wf = ReviewWorkflow {
            detail: ReviewDetail {
                url: String::new(),
                audit_workflow_url: String::new(),
                agent_online: false,
                review: Review {
                    id: "rev1".to_string(),
                    project: "krakozhia".to_string(),
                    title: "Test".to_string(),
                    status: ReviewStatus::Open,
                    current_revision: 1,
                    created_at: now,
                    updated_at: now,
                    ..Default::default()
                },
                revisions: vec![ReviewRevisionInfo {
                    revision: 1,
                    head_sha: String::new(),
                    step_summary_md: String::new(),
                    status: RevisionStatus::Ready,
                    source_agent: String::new(),
                    created_at: now,
                }],
                revision: rev.clone(),
                files: Vec::new(),
                files_meta: Vec::new(),
                latest_audit: None,
            },
            all_revisions: vec![rev],
            pending_audit: None,
            active_cancel: None,
            cancel_reason: String::new(),
            next_finding_id: 1,
            next_run_id: 1,
            audit_seq: 0,
            temporal_ui_url: String::new(),
            node_sessions: BTreeMap::new(),
            file_count: 1,
            added_lines: 10,
            deleted_lines: 2,
        };
        if !skip_audit {
            wf.enqueue_audit(
                now,
                ReviewAuditMode::Full,
                0,
                input.reviewer_scope,
                input.snapshot_key,
                None,
                String::new(),
                String::new(),
                input.gate,
            );
        }
        wf
    }

    #[tokio::test]
    async fn full_lifecycle_triage_fix_plan_and_zero_findings() {
        let now = Utc::now();
        let finding = VerifiedFinding {
            title: "Race".to_string(),
            severity: ReviewFindingSeverity::High,
            likelihood: ReviewFindingLikelihood::High,
            category: ReviewFindingCategory::Bug,
            file_path: "src/lib.rs".to_string(),
            side: ReviewFindingSide::After,
            start_line: 1,
            end_line: 1,
            anchor_verified: true,
            ..Default::default()
        };
        let ops = FakeOps {
            wf: RefCell::new(base_wf(now, false)),
            now,
            findings_to_emit: vec![finding],
            cancelled: false,
            fail_planner: None,
        };
        let spec = ops.wf.borrow_mut().pending_audit.take().unwrap();
        run_audit_pass(&ops, &spec).await.unwrap();
        let st = ops.wf.borrow().snapshot_state();
        assert_eq!(st.phase, ReviewPhase::AwaitingTriage);
        assert_eq!(st.detail.latest_audit.as_ref().unwrap().findings.len(), 1);

        let audit_id = st.detail.latest_audit.unwrap().audit.id;
        // Duplicate self rejected.
        let dup_err = validate_triage_decisions(
            &ops.wf
                .borrow()
                .detail
                .latest_audit
                .as_ref()
                .unwrap()
                .findings,
            &[TriageDecisionInput {
                finding_id: 1,
                triage_status: ReviewFindingTriageStatus::Confirmed,
                likelihood: None,
                duplicate_of_id: Some(1),
                main_agent_note: "bad".to_string(),
            }],
        );
        assert!(dup_err.is_err());

        ops.wf.borrow_mut().apply_submit_triage(
            now,
            SubmitTriageInput {
                audit_id: audit_id.clone(),
                summary_md: "verified".to_string(),
                decisions: vec![TriageDecisionInput {
                    finding_id: 1,
                    triage_status: ReviewFindingTriageStatus::Confirmed,
                    likelihood: None,
                    duplicate_of_id: None,
                    main_agent_note: "real race".to_string(),
                }],
            },
        );
        assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::AwaitingHuman);

        ops.wf.borrow_mut().apply_submit_fix_plan(
            now,
            SubmitFixPlanInput {
                audit_id,
                approved_finding_ids: vec![1],
            },
        );
        assert_eq!(ops.wf.borrow().derive_phase(), ReviewPhase::FixesApproved);

        // Zero-finding pass skips triage straight to AwaitingHuman.
        let zero_ops = FakeOps {
            wf: RefCell::new(base_wf(now, false)),
            now,
            findings_to_emit: Vec::new(),
            cancelled: false,
            fail_planner: None,
        };
        let zspec = zero_ops.wf.borrow_mut().pending_audit.take().unwrap();
        run_audit_pass(&zero_ops, &zspec).await.unwrap();
        assert_eq!(
            zero_ops.wf.borrow().derive_phase(),
            ReviewPhase::AwaitingHuman
        );
    }

    #[tokio::test]
    async fn planner_failure_marks_agy_only_audit_failed() {
        let now = Utc::now();
        let mut wf = base_wf(now, true);
        wf.enqueue_audit(
            now,
            ReviewAuditMode::Full,
            0,
            ReviewerScope::AgyOnly,
            "reviews/rev1/rev-1.tar.zst".to_string(),
            None,
            String::new(),
            String::new(),
            krakozhia_protocol::temporal::AuditManifestGate::default(),
        );
        let ops = FakeOps {
            wf: RefCell::new(wf),
            now,
            findings_to_emit: Vec::new(),
            cancelled: false,
            fail_planner: Some("planner timeout".to_string()),
        };
        let spec = ops.wf.borrow_mut().pending_audit.take().unwrap();
        run_audit_pass(&ops, &spec).await.unwrap();
        let st = ops.wf.borrow().snapshot_state();
        assert_eq!(st.phase, ReviewPhase::Failed);
        assert_eq!(
            st.detail.latest_audit.as_ref().unwrap().audit.status,
            ReviewAuditStatus::Failed
        );
    }
}
