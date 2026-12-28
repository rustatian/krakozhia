//! Deterministic per-node execution tracker for an in-process audit pass.

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAuditRun, ReviewAuditRunStatus, ReviewModelConfig, ReviewStep,
};
use krakozhia_protocol::temporal::{
    DeduplicateOutcome, PlanOutcome, StepOutcome, VerifyBatchOutcome,
};

use super::AuditProgress;

#[derive(Clone, Copy)]
pub(super) struct NodeSpec<'a> {
    pub key: &'a str,
    pub step: ReviewStep,
    pub label: &'a str,
}

impl NodeSpec<'static> {
    pub(super) const fn from_step(step: ReviewStep) -> Self {
        Self {
            key: step.node_key(),
            step,
            label: step.label(),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct StepTimes {
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

pub(super) struct PassRunTracker {
    audit_id: String,
    models: ReviewModelConfig,
    next_run_id: i64,
    pub(super) runs: Vec<ReviewAuditRun>,
}

impl PassRunTracker {
    pub(super) fn new(audit_id: String, models: ReviewModelConfig) -> Self {
        Self {
            audit_id,
            models,
            next_run_id: 1,
            runs: Vec::new(),
        }
    }

    fn upsert(&mut self, step: ReviewStep, now: DateTime<Utc>) -> &mut ReviewAuditRun {
        self.upsert_with_key(step.node_key(), step, step.label(), now)
    }

    fn upsert_with_key(
        &mut self,
        node_key: &str,
        step: ReviewStep,
        label: &str,
        now: DateTime<Utc>,
    ) -> &mut ReviewAuditRun {
        if let Some(idx) = self.runs.iter().position(|r| r.node_key == node_key) {
            return &mut self.runs[idx];
        }
        let id = self.next_run_id;
        self.next_run_id += 1;
        let idx = self.runs.len();
        self.runs.push(ReviewAuditRun::queued_with_key(
            id,
            &self.audit_id,
            node_key,
            step,
            label,
            &self.models,
            now,
        ));
        &mut self.runs[idx]
    }

    pub(super) fn mark_running(
        &mut self,
        step: ReviewStep,
        stage: &str,
        now: DateTime<Utc>,
    ) -> AuditProgress {
        self.mark_running_key(NodeSpec::from_step(step), stage, now)
    }

    pub(super) fn mark_running_key(
        &mut self,
        node: NodeSpec<'_>,
        stage: &str,
        now: DateTime<Utc>,
    ) -> AuditProgress {
        let run = self.upsert_with_key(node.key, node.step, node.label, now);
        run.status = ReviewAuditRunStatus::Running;
        run.stage_message = stage.to_string();
        run.started_at.get_or_insert(now);
        run.updated_at = now;
        self.progress(false)
    }

    fn mark_completed_key(
        &mut self,
        node: NodeSpec<'_>,
        times: StepTimes,
        now: DateTime<Utc>,
    ) -> &mut ReviewAuditRun {
        let run = self.upsert_with_key(node.key, node.step, node.label, now);
        run.status = ReviewAuditRunStatus::Completed;
        run.stage_message = "Completed".to_string();
        run.started_at = times.started_at.or(run.started_at);
        run.finished_at = times.finished_at.or(Some(now));
        run.updated_at = now;
        run
    }

    pub(super) fn mark_failed_key(
        &mut self,
        node: NodeSpec<'_>,
        error: &str,
        times: StepTimes,
        now: DateTime<Utc>,
    ) -> AuditProgress {
        let run = self.upsert_with_key(node.key, node.step, node.label, now);
        run.status = ReviewAuditRunStatus::Failed;
        run.stage_message = "Failed".to_string();
        run.error_message = error.to_string();
        run.started_at = times.started_at.or(run.started_at);
        run.finished_at = times.finished_at.or(Some(now));
        run.updated_at = now;
        self.progress(true)
    }

    pub(super) fn mark_failed(
        &mut self,
        step: ReviewStep,
        error: &str,
        times: StepTimes,
        now: DateTime<Utc>,
    ) -> AuditProgress {
        self.mark_failed_key(NodeSpec::from_step(step), error, times, now)
    }

    pub(super) fn mark_skipped_key(
        &mut self,
        node: NodeSpec<'_>,
        reason: &str,
        now: DateTime<Utc>,
    ) {
        let run = self.upsert_with_key(node.key, node.step, node.label, now);
        run.status = ReviewAuditRunStatus::Skipped;
        run.stage_message = "Skipped".to_string();
        run.skip_reason = reason.to_string();
        run.updated_at = now;
    }

    pub(super) fn mark_skipped(&mut self, step: ReviewStep, reason: &str, now: DateTime<Utc>) {
        self.mark_skipped_key(NodeSpec::from_step(step), reason, now);
    }

    pub(super) fn record_plan(&mut self, plan: &PlanOutcome, now: DateTime<Utc>) -> AuditProgress {
        let planner = self.mark_completed_key(
            NodeSpec::from_step(ReviewStep::Planner),
            StepTimes {
                started_at: plan.started_at,
                finished_at: plan.finished_at,
            },
            now,
        );
        if plan.used_fallback {
            planner.stage_message = "Fallback plan".to_string();
        }
        planner.error_message = plan.error_message.clone();

        for sk in &plan.skipped {
            self.mark_skipped(sk.lens.to_step(), &sk.reason, now);
        }
        for sp in &plan.steps {
            let run = self.upsert(sp.lens.to_step(), now);
            run.assigned_skills = sp.assigned_skills.clone();
            run.updated_at = now;
        }
        self.progress(true)
    }

    pub(super) fn record_step(
        &mut self,
        outcome: &StepOutcome,
        now: DateTime<Utc>,
    ) -> AuditProgress {
        match outcome {
            StepOutcome::Succeeded {
                step,
                findings,
                started_at,
                finished_at,
            } => {
                let run = self.mark_completed_key(
                    NodeSpec::from_step(*step),
                    StepTimes {
                        started_at: *started_at,
                        finished_at: *finished_at,
                    },
                    now,
                );
                run.raw_finding_count = i32::try_from(findings.len()).unwrap_or(i32::MAX);
                self.progress(true)
            }
            StepOutcome::Failed {
                step,
                error,
                started_at,
                finished_at,
            } => self.mark_failed(
                *step,
                error,
                StepTimes {
                    started_at: *started_at,
                    finished_at: *finished_at,
                },
                now,
            ),
        }
    }

    pub(super) fn record_dedup(
        &mut self,
        outcome: &DeduplicateOutcome,
        now: DateTime<Utc>,
    ) -> AuditProgress {
        match outcome {
            DeduplicateOutcome::Succeeded {
                started_at,
                finished_at,
                ..
            } => {
                self.mark_completed_key(
                    NodeSpec::from_step(ReviewStep::Deduplicator),
                    StepTimes {
                        started_at: *started_at,
                        finished_at: *finished_at,
                    },
                    now,
                );
                self.progress(true)
            }
            DeduplicateOutcome::Failed {
                error,
                started_at,
                finished_at,
            } => self.mark_failed(
                ReviewStep::Deduplicator,
                error,
                StepTimes {
                    started_at: *started_at,
                    finished_at: *finished_at,
                },
                now,
            ),
            DeduplicateOutcome::Skipped { reason } => {
                self.mark_skipped(ReviewStep::Deduplicator, reason, now);
                self.progress(true)
            }
        }
    }

    pub(super) fn record_verifier_batch(
        &mut self,
        batch_index: u32,
        finding_count: usize,
        outcome: &VerifyBatchOutcome,
        now: DateTime<Utc>,
    ) -> AuditProgress {
        let key = verifier_node_key(batch_index);
        let label = verifier_label(batch_index);
        let node = NodeSpec {
            key: &key,
            step: ReviewStep::Verifier,
            label: &label,
        };
        match outcome {
            VerifyBatchOutcome::Succeeded {
                started_at,
                finished_at,
                ..
            } => {
                let run = self.mark_completed_key(
                    node,
                    StepTimes {
                        started_at: *started_at,
                        finished_at: *finished_at,
                    },
                    now,
                );
                run.raw_finding_count = i32::try_from(finding_count).unwrap_or(i32::MAX);
                self.progress(true)
            }
            VerifyBatchOutcome::Failed {
                error,
                started_at,
                finished_at,
                ..
            } => self.mark_failed_key(
                node,
                error,
                StepTimes {
                    started_at: *started_at,
                    finished_at: *finished_at,
                },
                now,
            ),
        }
    }

    pub(super) fn progress(&self, update_memo: bool) -> AuditProgress {
        AuditProgress {
            audit_id: self.audit_id.clone(),
            runs: self.runs.clone(),
            update_memo,
        }
    }
}

pub(super) fn verifier_node_key(batch_index: u32) -> String {
    format!("verifier-{batch_index}")
}

pub(super) fn verifier_label(batch_index: u32) -> String {
    format!("Verifier #{batch_index}")
}
