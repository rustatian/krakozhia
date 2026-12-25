//! Validators, entity state transitions, summary building, and progress reducers for `ReviewWorkflow`.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAudit, ReviewAuditDetailResponse, ReviewAuditMode, ReviewAuditNodeKind, ReviewAuditRun,
    ReviewAuditRunStatus, ReviewAuditStatus, ReviewAuditSummary, ReviewModelConfig, ReviewStep,
};
use krakozhia_protocol::finding::{ReviewFindingHumanDecision, ReviewFindingTriageStatus};
use krakozhia_protocol::review::{
    ReviewRevision, ReviewRevisionInfo, ReviewStatus, ReviewSummary, RevisionStatus,
};
use krakozhia_protocol::temporal::{
    AuditManifestGate, AuditPassWorkflowInput, AuditPassWorkflowOutput, AuditProgressEvent,
    CancelAuditInput, PlanOutcome, PushRevisionInput, REVIEW_MEMO_KEY, ReviewActivityContext,
    ReviewPhase, ReviewWorkflowState, StepOutcome, SubmitFixPlanInput, SubmitTriageInput,
    SynthesisOutcome, UpdateReviewStatusInput, review_workflow_id,
};
use temporalio_common::MemoValue;
use temporalio_sdk::SyncWorkflowContext;

use super::render::{
    apply_synthesis_output, build_graph_edges, render_prior_triage_summary,
    validate_triage_decisions,
};
use super::{BoxErr, ReviewWorkflow, val_err};

/// Named parameters for queuing one revision audit pass.
pub(crate) struct EnqueueAuditRequest {
    pub mode: ReviewAuditMode,
    pub base_revision: i32,
    pub snapshot_key: String,
    pub base_snapshot_key: Option<String>,
    pub prior_triage_md: String,
    pub gate: AuditManifestGate,
    pub models: ReviewModelConfig,
}

impl ReviewWorkflow {
    pub(crate) fn is_closed(&self) -> bool {
        matches!(
            self.detail.review.status,
            ReviewStatus::Approved | ReviewStatus::Archived
        )
    }

    pub(crate) fn sync_memo_sync(&self, ctx: &mut SyncWorkflowContext<Self>) {
        let summary = self.build_summary();
        let _ = ctx.upsert_memo([(REVIEW_MEMO_KEY, Some(MemoValue::new(summary)))]);
    }

    fn require_current_audit(
        &self,
        audit_id: &str,
        missing_msg: &str,
    ) -> Result<&ReviewAuditDetailResponse, BoxErr> {
        let Some(latest) = &self.detail.latest_audit else {
            return Err(val_err(missing_msg));
        };
        if latest.audit.revision != self.detail.review.current_revision {
            return Err(val_err("latest audit does not match current revision"));
        }
        if latest.audit.id != audit_id {
            return Err(val_err("audit_id does not match latest audit"));
        }
        Ok(latest)
    }

    pub(crate) fn check_push_revision(&self, input: &PushRevisionInput) -> Result<(), BoxErr> {
        if self.is_closed() {
            return Err(val_err("cannot push a revision to a closed review"));
        }
        if self.has_running_audit() {
            return Err(val_err("cannot push a revision while an audit is running"));
        }
        let next_rev = self.detail.review.current_revision + 1;
        if let Some(expected) = input.expected_revision
            && expected != next_rev
        {
            return Err(val_err(format!(
                "expected next revision {expected}, workflow next revision is {next_rev}"
            )));
        }
        if input.snapshot_key.trim().is_empty() {
            return Err(val_err("snapshot_key is required"));
        }
        Ok(())
    }

    pub(crate) fn check_submit_triage(&self, input: &SubmitTriageInput) -> Result<(), BoxErr> {
        let latest =
            self.require_current_audit(&input.audit_id, "review has no audit to triage")?;
        if latest.audit.status != ReviewAuditStatus::AwaitingTriage {
            return Err(val_err("audit is not awaiting triage"));
        }
        validate_triage_decisions(&latest.findings, &input.decisions)
    }

    pub(crate) fn check_submit_fix_plan(&self, input: &SubmitFixPlanInput) -> Result<(), BoxErr> {
        let latest =
            self.require_current_audit(&input.audit_id, "review has no audit for fix plan")?;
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

    pub(crate) fn check_update_status(
        &self,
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
                && latest.audit.revision == self.detail.review.current_revision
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

    pub(crate) fn check_cancel_audit(&self, input: &CancelAuditInput) -> Result<(), BoxErr> {
        let latest =
            self.require_current_audit(&input.audit_id, "review has no audit to cancel")?;
        if latest.audit.status.is_terminal() {
            return Err(val_err(format!(
                "audit is already terminal ({})",
                latest.audit.status.as_str()
            )));
        }
        Ok(())
    }

    pub(crate) fn apply_update_status(
        &mut self,
        now: DateTime<Utc>,
        input: UpdateReviewStatusInput,
    ) {
        if input.status == ReviewStatus::Archived {
            let reason = "review archived".to_string();
            if let Some(token) = &self.active_cancel {
                self.cancel_reason = reason;
                token.cancel();
            } else if self.pending_audit.take().is_some()
                && let Some(latest) = &mut self.detail.latest_audit
                && !latest.audit.status.is_terminal()
            {
                mark_audit_cancelled(latest, &reason, now);
            }
        }
        self.detail.review.status = input.status;
        self.detail.review.updated_at = now;
    }

    pub(crate) fn apply_cancel_audit(&mut self, now: DateTime<Utc>, input: CancelAuditInput) {
        let reason = if input.reason.trim().is_empty() {
            "cancelled by operator".to_string()
        } else {
            input.reason.trim().to_string()
        };
        if let Some(token) = &self.active_cancel {
            self.cancel_reason = reason;
            token.cancel();
            return;
        }
        self.pending_audit = None;
        if let Some(latest) = &mut self.detail.latest_audit
            && !latest.audit.status.is_terminal()
        {
            mark_audit_cancelled(latest, &reason, now);
            self.detail.review.updated_at = now;
        }
    }

    pub(crate) fn derive_phase(&self) -> ReviewPhase {
        match self.detail.review.status {
            ReviewStatus::Approved => return ReviewPhase::Approved,
            ReviewStatus::Archived => return ReviewPhase::Archived,
            ReviewStatus::Draft | ReviewStatus::Open | ReviewStatus::ChangesRequested => {}
        }
        if self.pending_audit.is_some() {
            return ReviewPhase::Reviewing;
        }
        match self.detail.latest_audit.as_ref().map(|a| a.audit.status) {
            Some(ReviewAuditStatus::Queued | ReviewAuditStatus::Reviewing) => {
                ReviewPhase::Reviewing
            }
            Some(ReviewAuditStatus::AwaitingTriage) => ReviewPhase::AwaitingTriage,
            Some(ReviewAuditStatus::FixesApproved) => ReviewPhase::FixesApproved,
            Some(ReviewAuditStatus::Failed) => ReviewPhase::Failed,
            Some(
                ReviewAuditStatus::AwaitingHuman
                | ReviewAuditStatus::Completed
                | ReviewAuditStatus::Cancelled,
            )
            | None => ReviewPhase::AwaitingHuman,
        }
    }

    pub(crate) fn snapshot_state(&self) -> ReviewWorkflowState {
        ReviewWorkflowState {
            detail: self.detail.clone(),
            phase: self.derive_phase(),
        }
    }

    pub(crate) fn build_summary(&self) -> ReviewSummary {
        let audit_summary = self.detail.latest_audit.as_ref().map(|detail| {
            let mut total_reviewers = 0i32;
            let mut done_reviewers = 0i32;
            let mut failed_reviewers = 0i32;
            for run in &detail.runs {
                if matches!(
                    run.node_kind,
                    ReviewAuditNodeKind::Reviewer | ReviewAuditNodeKind::Specialist
                ) && run.status != ReviewAuditRunStatus::Skipped
                {
                    total_reviewers += 1;
                    match run.status {
                        ReviewAuditRunStatus::Completed => done_reviewers += 1,
                        ReviewAuditRunStatus::Failed => failed_reviewers += 1,
                        ReviewAuditRunStatus::Queued
                        | ReviewAuditRunStatus::Running
                        | ReviewAuditRunStatus::Cancelled
                        | ReviewAuditRunStatus::Skipped => {}
                    }
                }
            }
            let mut total_findings = 0i32;
            let mut confirmed_count = 0i32;
            let mut dismissed_count = 0i32;
            let mut approved_fix_count = 0i32;
            let mut fixed_count = 0i32;
            for f in &detail.findings {
                if f.duplicate_of_id.is_some() {
                    continue;
                }
                total_findings += 1;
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

        let mut summary_review = self.detail.review.clone();
        summary_review.design_doc_md.clear();

        ReviewSummary {
            review: summary_review,
            file_count: self.file_count,
            added_lines: self.added_lines,
            deleted_lines: self.deleted_lines,
            latest_revision_status: self.detail.revision.status,
            audit_summary,
        }
    }

    fn has_running_audit(&self) -> bool {
        self.pending_audit.is_some()
            || self.detail.latest_audit.as_ref().is_some_and(|a| {
                a.audit.revision == self.detail.review.current_revision
                    && matches!(
                        a.audit.status,
                        ReviewAuditStatus::Queued | ReviewAuditStatus::Reviewing
                    )
            })
    }

    pub(crate) fn enqueue_audit(&mut self, now: DateTime<Utc>, req: EnqueueAuditRequest) {
        self.audit_seq += 1;
        let audit_id = format!("{}-a{}", self.detail.review.id, self.audit_seq);
        let audit = ReviewAudit {
            id: audit_id.clone(),
            review_id: self.detail.review.id.clone(),
            revision: self.detail.review.current_revision,
            mode: req.mode,
            base_revision: req.base_revision,
            workflow_id: review_workflow_id(&self.detail.review.id),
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
            mode: req.mode,
            base_revision: req.base_revision,
            snapshot_key: req.snapshot_key,
            base_snapshot_key: req.base_snapshot_key,
            summary_md: self.detail.revision.summary_md.clone(),
            step_summary_md: self.detail.revision.step_summary_md.clone(),
            tests: self.detail.revision.tests.clone(),
            prior_triage_md: req.prior_triage_md,
            gate: req.gate,
            models: req.models,
        };
        self.pending_audit = Some(AuditPassWorkflowInput {
            ctx,
            next_finding_id: self.next_finding_id,
            prior_sessions: self.node_sessions.clone(),
        });
    }

    pub(crate) fn apply_push_revision(&mut self, now: DateTime<Utc>, input: PushRevisionInput) {
        let fixed_set: BTreeSet<i64> = input.fixed_finding_ids.iter().copied().collect();
        let next_rev = self.detail.review.current_revision + 1;

        if let Some(latest) = self.detail.latest_audit.take()
            && !matches!(
                latest.audit.status,
                ReviewAuditStatus::Failed | ReviewAuditStatus::Cancelled
            )
        {
            self.prior_audit = Some(latest);
        }
        if let Some(prior) = &mut self.prior_audit
            && !fixed_set.is_empty()
        {
            for finding in &mut prior.findings {
                if fixed_set.contains(&finding.id) {
                    finding.fixed_in_revision = next_rev;
                    finding.updated_at = now;
                }
            }
        }

        let prior_triage_md = self
            .prior_audit
            .as_ref()
            .map(render_prior_triage_summary)
            .unwrap_or_default();
        let base_revision = self.prior_audit.as_ref().map_or(0, |a| a.audit.revision);

        if !input.title.trim().is_empty() {
            self.detail.review.title = input.title.trim().to_string();
        }
        if !input.design_doc_md.trim().is_empty() {
            self.detail.review.design_doc_md = input.design_doc_md;
        }
        if let Some(models) = input.models {
            self.models = models;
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
        self.detail.revision = revision;

        if !input.skip_audit {
            let base_snapshot_key = self.last_audited_snapshot_key.clone();
            let is_delta =
                base_revision > 0 && base_revision < next_rev && base_snapshot_key.is_some();
            let mode = if is_delta {
                ReviewAuditMode::Delta
            } else {
                ReviewAuditMode::Full
            };
            self.enqueue_audit(
                now,
                EnqueueAuditRequest {
                    mode,
                    base_revision: if is_delta { base_revision } else { 0 },
                    snapshot_key: input.snapshot_key,
                    base_snapshot_key: if is_delta { base_snapshot_key } else { None },
                    prior_triage_md,
                    gate: input.gate,
                    models: self.models.clone(),
                },
            );
        }
    }

    pub(crate) fn apply_submit_triage(&mut self, now: DateTime<Utc>, input: SubmitTriageInput) {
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
                finding.duplicate_of_id = dec.duplicate_of_id;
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

    pub(crate) fn apply_submit_fix_plan(&mut self, now: DateTime<Utc>, input: SubmitFixPlanInput) {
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

    pub(crate) fn apply_audit_progress(&mut self, event: AuditProgressEvent) {
        let expected_id = match &event {
            AuditProgressEvent::StepRunning { audit_id, .. }
            | AuditProgressEvent::PlanRecorded { audit_id, .. }
            | AuditProgressEvent::StepRecorded { audit_id, .. }
            | AuditProgressEvent::SynthRecorded { audit_id, .. } => audit_id.as_str(),
        };
        let matches_latest = self
            .detail
            .latest_audit
            .as_ref()
            .is_some_and(|a| a.audit.id == expected_id);
        if !matches_latest {
            return;
        }
        match event {
            AuditProgressEvent::StepRunning {
                step, stage, at, ..
            } => self.set_run_running(step, &stage, at),
            AuditProgressEvent::PlanRecorded { plan, at, .. } => {
                self.record_plan_outcome(&plan, at);
            }
            AuditProgressEvent::StepRecorded { outcome, at, .. } => {
                self.record_step_outcome(&outcome, at);
            }
            AuditProgressEvent::SynthRecorded { outcome, at, .. } => {
                self.record_synth_outcome(&outcome, at);
            }
        }
    }

    fn set_run_running(&mut self, step: ReviewStep, stage: &str, now: DateTime<Utc>) {
        let Some(latest) = &mut self.detail.latest_audit else {
            return;
        };
        let audit_id = latest.audit.id.clone();
        let run = upsert_run(
            &mut latest.runs,
            &audit_id,
            &mut self.next_run_id,
            step,
            &self.models,
            now,
        );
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
                let Some(latest) = &mut self.detail.latest_audit else {
                    return;
                };
                let audit_id = latest.audit.id.clone();
                let run = upsert_run(
                    &mut latest.runs,
                    &audit_id,
                    &mut self.next_run_id,
                    *step,
                    &self.models,
                    now,
                );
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
                let Some(latest) = &mut self.detail.latest_audit else {
                    return;
                };
                let audit_id = latest.audit.id.clone();
                let run = upsert_run(
                    &mut latest.runs,
                    &audit_id,
                    &mut self.next_run_id,
                    *step,
                    &self.models,
                    now,
                );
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
        let Some(latest) = &mut self.detail.latest_audit else {
            return;
        };
        let audit_id = latest.audit.id.clone();
        let planner_run = upsert_run(
            &mut latest.runs,
            &audit_id,
            &mut self.next_run_id,
            ReviewStep::Planner,
            &self.models,
            now,
        );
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
            let run = upsert_run(
                &mut latest.runs,
                &audit_id,
                &mut self.next_run_id,
                sk.lens.to_step(),
                &self.models,
                now,
            );
            run.status = ReviewAuditRunStatus::Skipped;
            run.skip_reason = sk.reason.clone();
            run.stage_message = "Skipped".to_string();
            run.updated_at = now;
        }
        for sp in &plan.steps {
            let step = sp.lens.to_step();
            let run = upsert_run(
                &mut latest.runs,
                &audit_id,
                &mut self.next_run_id,
                step,
                &self.models,
                now,
            );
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
        let Some(latest) = &mut self.detail.latest_audit else {
            return;
        };
        let audit_id = latest.audit.id.clone();
        let run = upsert_run(
            &mut latest.runs,
            &audit_id,
            &mut self.next_run_id,
            ReviewStep::Synthesizer,
            &self.models,
            now,
        );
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

    pub(crate) fn finalize_audit_results(
        &mut self,
        snapshot_key: &str,
        output: AuditPassWorkflowOutput,
        now: DateTime<Utc>,
    ) {
        // Reconcile planner, step, and synthesis outcomes in case any progress signal was dropped or arrived late.
        if let Some(plan) = &output.plan {
            self.record_plan_outcome(plan, now);
        }
        for outcome in &output.steps {
            self.record_step_outcome(outcome, now);
        }
        if let Some(synth) = &output.synthesis {
            self.record_synth_outcome(synth, now);
        }

        let any_failed = output
            .steps
            .iter()
            .any(|outcome| matches!(outcome, StepOutcome::Failed { .. }));
        let any_succeeded = output
            .steps
            .iter()
            .any(|outcome| matches!(outcome, StepOutcome::Succeeded { .. }));

        let mut all_findings = output.findings;
        self.next_finding_id = self.next_finding_id.max(output.next_finding_id);
        if let Some(max_id) = all_findings.iter().map(|f| f.id).max() {
            self.next_finding_id = self.next_finding_id.max(max_id + 1);
        }

        if let Some(SynthesisOutcome::Succeeded { output: synth, .. }) = &output.synthesis {
            apply_synthesis_output(&mut all_findings, synth, now);
        }

        let mut completed_successfully = false;
        if let Some(latest) = &mut self.detail.latest_audit {
            latest.findings = all_findings;
            latest.audit.graph_edges = build_graph_edges(&latest.runs);
            latest.audit.updated_at = now;
            if output.cancelled {
                mark_audit_cancelled(latest, &self.cancel_reason, now);
            } else if any_failed && !any_succeeded {
                latest.audit.status = ReviewAuditStatus::Failed;
                latest.audit.error_message = "all reviewer steps failed".to_string();
            } else if latest.findings.iter().any(|f| {
                f.duplicate_of_id.is_none() && f.triage_status == ReviewFindingTriageStatus::Pending
            }) {
                latest.audit.status = ReviewAuditStatus::AwaitingTriage;
                completed_successfully = true;
            } else {
                latest.audit.status = ReviewAuditStatus::AwaitingHuman;
                completed_successfully = true;
            }
        }
        if completed_successfully && !snapshot_key.trim().is_empty() {
            self.last_audited_snapshot_key = Some(snapshot_key.to_string());
        }
        self.detail.review.updated_at = now;
    }

    pub(crate) fn finalize_audit_error(&mut self, error: &str, now: DateTime<Utc>) {
        if let Some(latest) = &mut self.detail.latest_audit {
            for run in &mut latest.runs {
                if matches!(
                    run.status,
                    ReviewAuditRunStatus::Queued | ReviewAuditRunStatus::Running
                ) {
                    run.status = ReviewAuditRunStatus::Failed;
                    run.stage_message = "Failed".to_string();
                    run.error_message = error.to_string();
                    run.finished_at = Some(now);
                    run.updated_at = now;
                }
            }
            latest.audit.graph_edges = build_graph_edges(&latest.runs);
            latest.audit.status = ReviewAuditStatus::Failed;
            latest.audit.error_message = error.to_string();
            latest.audit.updated_at = now;
        }
        self.detail.review.updated_at = now;
    }
}

fn upsert_run<'a>(
    runs: &'a mut Vec<ReviewAuditRun>,
    audit_id: &str,
    next_run_id: &mut i64,
    step: ReviewStep,
    models: &ReviewModelConfig,
    now: DateTime<Utc>,
) -> &'a mut ReviewAuditRun {
    if let Some(idx) = runs.iter().position(|r| r.node_key == step.node_key()) {
        return &mut runs[idx];
    }
    let id = *next_run_id;
    *next_run_id += 1;
    let idx = runs.len();
    runs.push(ReviewAuditRun::queued(id, audit_id, step, models, now));
    &mut runs[idx]
}

fn mark_audit_cancelled(latest: &mut ReviewAuditDetailResponse, reason: &str, now: DateTime<Utc>) {
    for run in &mut latest.runs {
        if matches!(
            run.status,
            ReviewAuditRunStatus::Queued | ReviewAuditRunStatus::Running
        ) {
            run.status = ReviewAuditRunStatus::Cancelled;
            run.stage_message = "Cancelled".to_string();
            run.finished_at = Some(now);
            run.updated_at = now;
        }
    }
    latest.audit.status = ReviewAuditStatus::Cancelled;
    latest.audit.error_message = reason.to_string();
    latest.audit.updated_at = now;
}
