//! State transitions, audit progress updates, phase derivation, memo summaries, and KB sync payload assembly.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAudit, ReviewAuditDetailResponse, ReviewAuditMode, ReviewAuditRunStatus,
    ReviewAuditStatus, ReviewAuditSummary, ReviewDepth,
};
use krakozhia_protocol::finding::{
    FindingVerificationStatus, ReviewFindingHumanDecision, ReviewFindingTriageStatus,
};
use krakozhia_protocol::kb::KbReviewSyncPayload;
use krakozhia_protocol::review::{ReviewRevision, ReviewRevisionInfo, ReviewStatus, ReviewSummary};
use krakozhia_protocol::temporal::{
    AuditManifestGate, AuditPassWorkflowInput, AuditPassWorkflowOutput, AuditProgress,
    CancelAuditInput, PushRevisionInput, REVIEW_MEMO_KEY, ReviewActivityContext, ReviewPhase,
    ReviewWorkflowState, SubmitDisputeInput, SubmitFixPlanInput, UpdateReviewStatusInput,
};
use krakozhia_protocol::truncate_utf8;
use temporalio_common::MemoValue;
use temporalio_sdk::SyncWorkflowContext;

use super::ReviewWorkflow;
use super::render::render_prior_decisions_summary;

/// Soft payload ceiling keeping Temporal KB-sync activity inputs safely under Temporal's 2 MiB limit.
const MAX_KB_SYNC_PAYLOAD_BYTES: usize = 1_500_000;
const TRIMMED_SNIPPET_BYTES: usize = 512;
const TRIMMED_PROSE_BYTES: usize = 1024;

/// Cleanly audited revision baseline used as the `base/` snapshot for the next Delta pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuditedSnapshotBaseline {
    pub(crate) revision: i32,
    pub(crate) snapshot_key: String,
}

/// Parameters for queuing one revision audit pass.
pub(crate) struct EnqueueAuditRequest {
    pub snapshot_key: String,
    pub base: Option<AuditedSnapshotBaseline>,
    pub prior_decisions_md: String,
    pub gate: AuditManifestGate,
    pub depth: ReviewDepth,
}

impl ReviewWorkflow {
    pub(crate) fn is_closed(&self) -> bool {
        self.detail.review.status.is_closed()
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

        let is_cancelled = output.cancelled;
        if let Some(latest) = &mut self.detail.latest_audit {
            if !output.runs.is_empty() {
                latest.runs = output.runs;
            }
            if !is_cancelled {
                latest.findings = output.findings;
            }
            if !output.summary_md.trim().is_empty() {
                latest.audit.triage_summary_md = output.summary_md;
            }
            latest.audit.updated_at = now;
            if is_cancelled {
                let reason = if !self.cancel_reason.trim().is_empty() {
                    self.cancel_reason.as_str()
                } else {
                    "audit cancelled"
                };
                cancel_audit_runs(latest, reason, now);
            } else if output.any_failed && !output.any_succeeded {
                latest.audit.status = ReviewAuditStatus::Failed;
                latest.audit.error_message = if output.error_message.trim().is_empty() {
                    "all reviewer steps failed".to_string()
                } else {
                    output.error_message
                };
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
        self.kb_sync_needed = true;
    }

    fn cancel_active_or_pending_audit(&mut self, reason: &str, now: DateTime<Utc>) -> bool {
        if let Some(token) = &self.active_cancel {
            self.cancel_reason = reason.to_string();
            token.cancel();
            return false;
        }
        self.pending_audit = None;
        if let Some(latest) = &mut self.detail.latest_audit
            && !latest.audit.status.is_terminal()
        {
            cancel_audit_runs(latest, reason, now);
            return true;
        }
        false
    }

    pub(crate) fn apply_update_status(
        &mut self,
        now: DateTime<Utc>,
        input: UpdateReviewStatusInput,
    ) {
        self.detail.review.status = input.status;
        self.detail.review.updated_at = now;
        self.kb_sync_needed = true;
    }

    pub(crate) fn apply_cancel_audit(&mut self, now: DateTime<Utc>, input: CancelAuditInput) {
        let trimmed = input.reason.trim();
        let reason = if trimmed.is_empty() {
            "cancelled by operator"
        } else {
            trimmed
        };
        if self.cancel_active_or_pending_audit(reason, now) {
            self.detail.review.updated_at = now;
            self.kb_sync_needed = true;
        }
    }

    pub(crate) fn derive_phase(&self) -> ReviewPhase {
        match self.detail.review.status {
            ReviewStatus::Approved => return ReviewPhase::Approved,
            ReviewStatus::Open | ReviewStatus::ChangesRequested => {}
        }
        if self.pending_audit.is_some() {
            return ReviewPhase::Reviewing;
        }
        match self.detail.latest_audit.as_ref().map(|a| a.audit.status) {
            Some(ReviewAuditStatus::Reviewing) => ReviewPhase::Reviewing,
            Some(ReviewAuditStatus::FixesApproved) => ReviewPhase::FixesApproved,
            Some(ReviewAuditStatus::Failed) => ReviewPhase::Failed,
            Some(
                ReviewAuditStatus::AwaitingHuman
                | ReviewAuditStatus::AwaitingTriage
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
            models: self.models.clone(),
            warnings: Vec::new(),
        }
    }

    pub(crate) fn build_summary(&self) -> ReviewSummary {
        let audit_summary = self.detail.latest_audit.as_ref().map(|detail| {
            let mut total_reviewers = 0i32;
            let mut done_reviewers = 0i32;
            let mut failed_reviewers = 0i32;
            for run in &detail.runs {
                if run.node_kind.is_reviewer() && run.status != ReviewAuditRunStatus::Skipped {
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
            let mut unverified_count = 0i32;
            let mut disputed_count = 0i32;
            let mut approved_fix_count = 0i32;
            let mut fixed_count = 0i32;
            for f in &detail.findings {
                if f.duplicate_of_id.is_some() {
                    continue;
                }
                total_findings += 1;
                match f.verification_status {
                    FindingVerificationStatus::Verified => confirmed_count += 1,
                    FindingVerificationStatus::VerifierDismissed
                    | FindingVerificationStatus::HumanDismissed => dismissed_count += 1,
                    FindingVerificationStatus::Unverified => unverified_count += 1,
                    FindingVerificationStatus::Disputed => disputed_count += 1,
                    FindingVerificationStatus::Pending => {}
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
                unverified_count,
                disputed_count,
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
            has_warnings: false,
        }
    }

    pub(crate) fn build_kb_sync_payload(&self) -> KbReviewSyncPayload {
        let mut audits = self.audit_history.clone();
        if let Some(latest) = &self.detail.latest_audit {
            audits.push(latest.clone());
        }
        let mut payload = KbReviewSyncPayload {
            review: self.detail.review.clone(),
            file_count: self.file_count,
            added_lines: self.added_lines,
            deleted_lines: self.deleted_lines,
            revisions: self.revision_history.clone(),
            audits,
        };
        if exceeds_kb_payload_limit(&payload) {
            for audit in &mut payload.audits {
                for finding in &mut audit.findings {
                    trim_field(&mut finding.code_snippet, TRIMMED_SNIPPET_BYTES);
                    finding.references.clear();
                }
            }
        }
        if exceeds_kb_payload_limit(&payload) {
            for audit in &mut payload.audits {
                for finding in &mut audit.findings {
                    trim_field(&mut finding.body_md, TRIMMED_PROSE_BYTES);
                    trim_field(&mut finding.trigger_md, TRIMMED_PROSE_BYTES);
                    trim_field(&mut finding.suggested_fix_md, TRIMMED_PROSE_BYTES);
                    trim_field(&mut finding.verifier_note, TRIMMED_PROSE_BYTES);
                    trim_field(&mut finding.dispute_note, TRIMMED_PROSE_BYTES);
                    trim_field(&mut finding.main_agent_note, TRIMMED_PROSE_BYTES);
                }
            }
        }
        if exceeds_kb_payload_limit(&payload) && payload.audits.len() > 1 {
            // Prior audits are already stored idempotently in krakozhia-kb; keep only the latest audit.
            if let Some(last) = payload.audits.pop() {
                payload.audits = vec![last];
            }
        }
        payload
    }

    pub(crate) fn enqueue_audit(&mut self, now: DateTime<Utc>, req: EnqueueAuditRequest) {
        self.audit_seq += 1;
        let audit_id = format!("{}-a{}", self.detail.review.id, self.audit_seq);
        let mode = if req.base.is_some() {
            ReviewAuditMode::Delta
        } else {
            ReviewAuditMode::Full
        };
        let base_revision = req.base.as_ref().map_or(0, |b| b.revision);
        let base_snapshot_key = req.base.map(|b| b.snapshot_key);
        let audit = ReviewAudit {
            id: audit_id.clone(),
            review_id: self.detail.review.id.clone(),
            revision: self.detail.review.current_revision,
            mode,
            depth: req.depth,
            base_revision,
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
            mode,
            depth: req.depth,
            base_revision,
            snapshot_key: req.snapshot_key,
            base_snapshot_key,
            summary_md: self.detail.revision.summary_md.clone(),
            step_summary_md: self.detail.revision.step_summary_md.clone(),
            prior_triage_md: req.prior_decisions_md,
            gate: req.gate,
            models: self.models.clone(),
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
            self.audit_history.push(latest);
        }
        if !fixed_set.is_empty() {
            for prior in &mut self.audit_history {
                for finding in &mut prior.findings {
                    if fixed_set.contains(&finding.id) && finding.fixed_in_revision == 0 {
                        finding.fixed_in_revision = next_rev;
                        finding.updated_at = now;
                    }
                }
            }
        }

        let prior_decisions_md = render_prior_decisions_summary(&self.audit_history);
        let latest_prior_rev = self.audit_history.last().map_or(0, |a| a.audit.revision);

        let title = input.title.trim();
        if !title.is_empty() {
            self.detail.review.title = title.to_string();
        }
        if let Some(models) = input.models {
            self.models = models;
        }
        let depth = input.depth.unwrap_or(self.detail.review.depth);
        self.detail.review.depth = depth;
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
            depth,
            created_at: now,
        };
        self.detail.revisions.push(ReviewRevisionInfo {
            revision: next_rev,
            head_sha: input.head_sha,
            step_summary_md: input.step_summary_md,
            created_at: now,
        });
        self.revision_history.push(revision.clone());
        self.detail.revision = revision;

        let base = if input.force_full || !input.gate.has_delta {
            None
        } else {
            self.last_audited_baseline
                .as_ref()
                .filter(|b| {
                    b.revision == latest_prior_rev && b.revision > 0 && b.revision < next_rev
                })
                .cloned()
        };
        self.enqueue_audit(
            now,
            EnqueueAuditRequest {
                snapshot_key: input.snapshot_key,
                base,
                prior_decisions_md,
                gate: input.gate,
                depth,
            },
        );
    }

    pub(crate) fn apply_submit_dispute(&mut self, now: DateTime<Utc>, input: SubmitDisputeInput) {
        let Some(latest) = &mut self.detail.latest_audit else {
            return;
        };
        let dispute_map: BTreeMap<i64, String> = input
            .disputes
            .into_iter()
            .map(|d| (d.finding_id, d.note.trim().to_string()))
            .collect();
        for finding in &mut latest.findings {
            let Some(note) = dispute_map.get(&finding.id) else {
                continue;
            };
            finding.verification_status = FindingVerificationStatus::Disputed;
            finding.dispute_note = note.clone();
            finding.human_decision = ReviewFindingHumanDecision::Pending;
            finding.triage_status = ReviewFindingTriageStatus::Pending;
            finding.updated_at = now;
        }
        latest.audit.status = ReviewAuditStatus::AwaitingHuman;
        latest.audit.updated_at = now;
        self.detail.review.updated_at = now;
        self.kb_sync_needed = true;
    }

    pub(crate) fn apply_submit_fix_plan(&mut self, now: DateTime<Utc>, input: SubmitFixPlanInput) {
        let Some(latest) = &mut self.detail.latest_audit else {
            return;
        };
        let approved_set: BTreeSet<i64> = input.approved_finding_ids.into_iter().collect();
        let dismissed_set: BTreeSet<i64> = input.dismissed_finding_ids.into_iter().collect();

        for finding in &mut latest.findings {
            if finding.duplicate_of_id.is_some() {
                continue;
            }
            if dismissed_set.contains(&finding.id) {
                finding.verification_status = FindingVerificationStatus::HumanDismissed;
                finding.triage_status = ReviewFindingTriageStatus::Dismissed;
                finding.human_decision = ReviewFindingHumanDecision::Rejected;
                finding.updated_at = now;
                continue;
            }
            if !finding.verification_status.is_actionable() {
                continue;
            }
            if approved_set.contains(&finding.id) {
                if finding.verification_status == FindingVerificationStatus::Disputed {
                    finding.verification_status = FindingVerificationStatus::Verified;
                }
                finding.triage_status = ReviewFindingTriageStatus::Confirmed;
                finding.human_decision = ReviewFindingHumanDecision::Approved;
                finding.updated_at = now;
            } else if !approved_set.is_empty() {
                finding.human_decision = ReviewFindingHumanDecision::Rejected;
                finding.updated_at = now;
            }
        }

        if !dismissed_set.is_empty() {
            for finding in &mut latest.findings {
                if let Some(canon) = finding.duplicate_of_id
                    && dismissed_set.contains(&canon)
                {
                    finding.verification_status = FindingVerificationStatus::HumanDismissed;
                    finding.triage_status = ReviewFindingTriageStatus::Dismissed;
                    finding.updated_at = now;
                }
            }
        }

        latest.audit.status = if approved_set.is_empty() {
            ReviewAuditStatus::AwaitingHuman
        } else {
            ReviewAuditStatus::FixesApproved
        };
        latest.audit.updated_at = now;
        self.detail.review.updated_at = now;
        self.kb_sync_needed = true;
    }
}

fn exceeds_kb_payload_limit(payload: &KbReviewSyncPayload) -> bool {
    serde_json::to_vec(payload).is_ok_and(|buf| buf.len() > MAX_KB_SYNC_PAYLOAD_BYTES)
}

fn trim_field(value: &mut String, max_bytes: usize) {
    if value.len() > max_bytes {
        *value = truncate_utf8(value, max_bytes).to_string();
    }
}

fn cancel_audit_runs(latest: &mut ReviewAuditDetailResponse, reason: &str, now: DateTime<Utc>) {
    latest.audit.status = ReviewAuditStatus::Cancelled;
    latest.audit.error_message = reason.to_string();
    latest.audit.updated_at = now;
    for run in &mut latest.runs {
        if matches!(
            run.status,
            ReviewAuditRunStatus::Queued | ReviewAuditRunStatus::Running
        ) {
            run.status = ReviewAuditRunStatus::Cancelled;
            run.stage_message = "Cancelled".to_string();
            if run.error_message.is_empty() {
                run.error_message = reason.to_string();
            }
            run.finished_at.get_or_insert(now);
            run.updated_at = now;
        }
    }
}
