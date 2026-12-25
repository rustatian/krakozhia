//! Live audit progress reducers and finalization logic for `ReviewWorkflow`.

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAuditDetailResponse, ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus,
    ReviewModelConfig, ReviewStep,
};
use krakozhia_protocol::finding::ReviewFindingTriageStatus;
use krakozhia_protocol::review::ReviewStatus;
use krakozhia_protocol::temporal::{
    AuditPassWorkflowOutput, AuditProgressEvent, PlanOutcome, StepRunSummary, SynthesisOutcome,
};

use super::ReviewWorkflow;
use super::render::{apply_synthesis_output, build_graph_edges};

impl ReviewWorkflow {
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
                self.record_step_summary(&outcome, at);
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

    fn record_step_summary(&mut self, outcome: &StepRunSummary, now: DateTime<Utc>) {
        let (step, session_id, started_at, finished_at) = match outcome {
            StepRunSummary::Succeeded {
                step,
                session_id,
                started_at,
                finished_at,
                ..
            }
            | StepRunSummary::Failed {
                step,
                session_id,
                started_at,
                finished_at,
                ..
            } => (*step, session_id.as_str(), *started_at, *finished_at),
        };
        if !session_id.is_empty() {
            self.node_sessions
                .insert(step.node_key().to_string(), session_id.to_string());
        }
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
        match outcome {
            StepRunSummary::Succeeded {
                summary_md,
                raw_finding_count,
                ..
            } => {
                run.status = ReviewAuditRunStatus::Completed;
                run.stage_message = "Completed".to_string();
                run.summary_md = summary_md.clone();
                run.raw_finding_count = i32::try_from(*raw_finding_count).unwrap_or(i32::MAX);
            }
            StepRunSummary::Failed { error, .. } => {
                run.status = ReviewAuditRunStatus::Failed;
                run.stage_message = "Failed".to_string();
                run.error_message = error.clone();
            }
        }
        run.session_id = session_id.to_string();
        run.started_at = started_at.or(run.started_at);
        run.finished_at = finished_at.or(Some(now));
        run.updated_at = now;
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
        if let Some(plan) = &output.plan {
            self.record_plan_outcome(plan, now);
        }
        for outcome in &output.steps {
            self.record_step_summary(outcome, now);
        }
        if let Some(synth) = &output.synthesis {
            self.record_synth_outcome(synth, now);
        }

        let any_failed = output
            .steps
            .iter()
            .any(|outcome| matches!(outcome, StepRunSummary::Failed { .. }));
        let any_succeeded = output
            .steps
            .iter()
            .any(|outcome| matches!(outcome, StepRunSummary::Succeeded { .. }));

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
            if output.cancelled || self.detail.review.status == ReviewStatus::Archived {
                let reason = if !self.cancel_reason.trim().is_empty() {
                    self.cancel_reason.as_str()
                } else if self.detail.review.status == ReviewStatus::Archived {
                    "review archived"
                } else {
                    "audit cancelled"
                };
                mark_audit_cancelled(latest, reason, now);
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
