//! Entity state transitions, audit progress application, phase derivation, and memo summaries.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAudit, ReviewAuditDetailResponse, ReviewAuditMode, ReviewAuditNodeKind,
    ReviewAuditRunStatus, ReviewAuditStatus, ReviewAuditSummary, ReviewModelConfig,
};
use krakozhia_protocol::finding::{ReviewFindingHumanDecision, ReviewFindingTriageStatus};
use krakozhia_protocol::review::{ReviewRevision, ReviewRevisionInfo, ReviewStatus, ReviewSummary};
use krakozhia_protocol::temporal::{
    AuditManifestGate, AuditPassWorkflowInput, AuditPassWorkflowOutput, AuditProgress,
    CancelAuditInput, PushRevisionInput, REVIEW_MEMO_KEY, ReviewActivityContext, ReviewPhase,
    ReviewWorkflowState, SubmitFixPlanInput, SubmitTriageInput, UpdateReviewStatusInput,
};
use temporalio_common::MemoValue;
use temporalio_sdk::SyncWorkflowContext;

use super::ReviewWorkflow;
use super::render::render_prior_triage_summary;

/// Cleanly audited revision baseline eligible as the `base/` snapshot for the next Delta pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuditedSnapshotBaseline {
    pub(crate) revision: i32,
    pub(crate) snapshot_key: String,
}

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

    pub(crate) fn has_running_audit(&self) -> bool {
        self.pending_audit.is_some()
            || self.detail.latest_audit.as_ref().is_some_and(|a| {
                a.audit.revision == self.detail.review.current_revision
                    && a.audit.status == ReviewAuditStatus::Reviewing
            })
    }

    pub(crate) fn apply_audit_progress(&mut self, progress: AuditProgress) -> bool {
        let Some(latest) = &mut self.detail.latest_audit else {
            return false;
        };
        if latest.audit.id != progress.audit_id {
            return false;
        }
        latest.runs = progress.runs;
        progress.update_memo
    }

    pub(crate) fn finalize_audit_results(
        &mut self,
        snapshot_key: &str,
        output: AuditPassWorkflowOutput,
        now: DateTime<Utc>,
    ) {
        self.next_finding_id = self.next_finding_id.max(output.next_finding_id);
        if let Some(max_id) = output.findings.iter().map(|f| f.id).max() {
            self.next_finding_id = self.next_finding_id.max(max_id + 1);
        }

        let is_cancelled = output.cancelled || self.detail.review.status == ReviewStatus::Archived;
        if let Some(latest) = &mut self.detail.latest_audit {
            if !output.runs.is_empty() {
                latest.runs = output.runs;
            }
            latest.findings = output.findings;
            if !output.summary_md.trim().is_empty() {
                latest.audit.triage_summary_md = output.summary_md;
            }
            latest.audit.updated_at = now;
            if is_cancelled {
                let reason = if !self.cancel_reason.trim().is_empty() {
                    self.cancel_reason.as_str()
                } else if self.detail.review.status == ReviewStatus::Archived {
                    "review archived"
                } else {
                    "audit cancelled"
                };
                mark_audit_cancelled(latest, reason, now);
            } else if output.any_failed && !output.any_succeeded {
                latest.audit.status = ReviewAuditStatus::Failed;
                latest.audit.error_message = if output.error_message.trim().is_empty() {
                    "all reviewer steps failed".to_string()
                } else {
                    output.error_message
                };
            } else if latest.findings.iter().any(|f| {
                f.duplicate_of_id.is_none() && f.triage_status == ReviewFindingTriageStatus::Pending
            }) {
                latest.audit.status = ReviewAuditStatus::AwaitingTriage;
                latest.audit.error_message = output.error_message;
            } else {
                latest.audit.status = ReviewAuditStatus::AwaitingHuman;
                latest.audit.error_message = output.error_message;
            }
        }
        if !is_cancelled
            && !output.any_failed
            && output.any_succeeded
            && !snapshot_key.trim().is_empty()
        {
            self.last_audited_baseline = Some(AuditedSnapshotBaseline {
                revision: self.detail.review.current_revision,
                snapshot_key: snapshot_key.to_string(),
            });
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
            latest.audit.status = ReviewAuditStatus::Failed;
            latest.audit.error_message = error.to_string();
            latest.audit.updated_at = now;
        }
        self.detail.review.updated_at = now;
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
            } else {
                self.pending_audit = None;
                if let Some(latest) = &mut self.detail.latest_audit
                    && !latest.audit.status.is_terminal()
                {
                    mark_audit_cancelled(latest, &reason, now);
                }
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
            ReviewStatus::Open | ReviewStatus::ChangesRequested => {}
        }
        if self.pending_audit.is_some() {
            return ReviewPhase::Reviewing;
        }
        match self.detail.latest_audit.as_ref().map(|a| a.audit.status) {
            Some(ReviewAuditStatus::Reviewing) => ReviewPhase::Reviewing,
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

        ReviewSummary {
            review: self.detail.review.clone(),
            file_count: self.file_count,
            added_lines: self.added_lines,
            deleted_lines: self.deleted_lines,
            audit_summary,
        }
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
            status: ReviewAuditStatus::Reviewing,
            triage_summary_md: String::new(),
            error_message: String::new(),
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
            prior_triage_md: req.prior_triage_md,
            gate: req.gate,
            models: req.models,
        };
        self.pending_audit = Some(AuditPassWorkflowInput {
            ctx,
            next_finding_id: self.next_finding_id,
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
            snapshot_origin: input.snapshot_origin,
            created_at: now,
        };
        self.detail.revisions.push(ReviewRevisionInfo {
            revision: next_rev,
            head_sha: input.head_sha,
            step_summary_md: input.step_summary_md,
            created_at: now,
        });
        self.detail.revision = revision;

        let base_snapshot_key = self
            .last_audited_baseline
            .as_ref()
            .filter(|b| b.revision == base_revision && b.revision > 0 && b.revision < next_rev)
            .map(|b| b.snapshot_key.clone());
        let is_delta = base_snapshot_key.is_some();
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
                base_snapshot_key,
                prior_triage_md,
                gate: input.gate,
                models: self.models.clone(),
            },
        );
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
        let dismissed_canonicals: BTreeSet<i64> = latest
            .findings
            .iter()
            .filter(|f| f.triage_status == ReviewFindingTriageStatus::Dismissed)
            .map(|f| f.id)
            .collect();
        for finding in &mut latest.findings {
            if !decision_map.contains_key(&finding.id)
                && finding.triage_status == ReviewFindingTriageStatus::Pending
                && finding
                    .duplicate_of_id
                    .is_some_and(|target| dismissed_canonicals.contains(&target))
            {
                finding.triage_status = ReviewFindingTriageStatus::Dismissed;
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
}

pub(crate) fn mark_audit_cancelled(
    latest: &mut ReviewAuditDetailResponse,
    reason: &str,
    now: DateTime<Utc>,
) {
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
