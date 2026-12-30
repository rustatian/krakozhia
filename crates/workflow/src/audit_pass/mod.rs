//! In-process 4-stage audit pass (Find, Deduplicate, Fan-Out Verify, Deterministic Rank).

mod ops;
mod tracker;

use std::cell::RefCell;
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use futures::future::join_all;
use krakozhia_protocol::audit::{ReviewAuditRun, ReviewStep};
use krakozhia_protocol::finding::{
    FindingVerificationStatus, ReviewFinding, ReviewFindingHumanDecision,
};
use krakozhia_protocol::lsp::LspWorkspacePrepareRequest;
use krakozhia_protocol::sanitize_inline;
use krakozhia_protocol::temporal::{
    DeduplicateInput, DeduplicateOutcome, GeneralReviewInput, PlanReviewInput,
    ReviewActivityContext, SpecialistReviewInput, StepOutcome, VerifyBatchInput,
    VerifyBatchOutcome,
};

pub(crate) use self::ops::{AuditOpError, AuditOps, TemporalAuditOps};
use self::tracker::{NodeSpec, PassRunTracker, StepTimes, verifier_label, verifier_node_key};
use crate::review::payload_gate::{GateAction, PayloadGate, check_payload_gate};
use crate::review::render::{
    apply_deduplication_output, apply_verifier_batch_verdicts, build_audit_summary,
    finalize_and_rank_findings, render_static_diagnostics_md,
};

/// Maximum candidate findings assigned to a single verifier worker batch.
pub(crate) const MAX_VERIFIER_BATCH_SIZE: usize = 3;
/// Maximum parallel verifier activities scheduled per wave (matches KEDA maxReplicaCount).
pub(crate) const MAX_PARALLEL_VERIFIERS: usize = 6;
const MAX_LSP_PREPARE_WARNINGS: usize = 8;
const MAX_LSP_WARNING_BYTES: usize = 240;

#[derive(Default)]
struct ReviewStageResult {
    outcomes: Vec<StepOutcome>,
    planner_error: Option<String>,
    cancelled: bool,
}

#[derive(Default)]
struct DedupStageResult {
    cancelled: bool,
    warning: Option<String>,
}

#[derive(Default)]
struct VerifyStageResult {
    all_batches_failed: bool,
    error_message: String,
    cancelled: bool,
    warnings: Vec<String>,
}

/// Input for one in-process audit pass inside `ReviewWorkflow`.
#[derive(Debug, Clone, Default)]
pub(crate) struct AuditPassInput {
    pub(crate) ctx: ReviewActivityContext,
    pub(crate) next_finding_id: i64,
}

/// Final output returned by one in-process audit pass inside `ReviewWorkflow`.
#[derive(Debug, Clone, Default)]
pub(crate) struct AuditPassOutput {
    pub(crate) runs: Vec<ReviewAuditRun>,
    pub(crate) findings: Vec<ReviewFinding>,
    pub(crate) summary_md: String,
    pub(crate) error_message: String,
    pub(crate) warnings: Vec<String>,
    pub(crate) any_succeeded: bool,
    pub(crate) any_failed: bool,
    pub(crate) next_finding_id: i64,
    pub(crate) cancelled: bool,
}

/// Live step progress snapshot applied inside `ReviewWorkflow`.
#[derive(Debug, Clone)]
pub(crate) struct AuditProgress {
    pub(crate) audit_id: String,
    pub(crate) runs: Vec<ReviewAuditRun>,
    pub(crate) update_memo: bool,
}

/// Deterministic verifier batch containing at most 3 findings grouped by file path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifierBatchPlan {
    pub(crate) batch_index: u32,
    pub(crate) finding_ids: Vec<i64>,
}

struct PreparedVerifierBatch {
    plan: VerifierBatchPlan,
    findings: Vec<ReviewFinding>,
}

struct CompletedVerifierBatch {
    plan: VerifierBatchPlan,
    outcome: Option<VerifyBatchOutcome>,
}

/// Groups eligible primary findings by file path into batches of at most 3 findings each.
pub(crate) fn build_verifier_batches(findings: &[ReviewFinding]) -> Vec<VerifierBatchPlan> {
    let mut by_file: BTreeMap<&str, Vec<i64>> = BTreeMap::new();
    for finding in findings {
        if finding.duplicate_of_id.is_some()
            || finding.verification_status != FindingVerificationStatus::Pending
        {
            continue;
        }
        by_file
            .entry(finding.file_path.as_str())
            .or_default()
            .push(finding.id);
    }

    let mut raw_batches: Vec<Vec<i64>> = Vec::new();
    for ids in by_file.into_values() {
        for chunk in ids.chunks(MAX_VERIFIER_BATCH_SIZE) {
            if let Some(last) = raw_batches.last_mut()
                && last.len() + chunk.len() <= MAX_VERIFIER_BATCH_SIZE
            {
                last.extend_from_slice(chunk);
            } else {
                raw_batches.push(chunk.to_vec());
            }
        }
    }

    raw_batches
        .into_iter()
        .enumerate()
        .map(|(idx, finding_ids)| VerifierBatchPlan {
            batch_index: u32::try_from(idx + 1).unwrap_or(u32::MAX),
            finding_ids,
        })
        .collect()
}

/// Runs Stage 0b LSP Prepare, Stage 1 Find, Stage 2 Deduplicate, Stage 3 Fan-Out Verify (waves of <=6), and Stage 4 Rank.
pub(crate) async fn execute_audit_pass<O: AuditOps>(
    ops: &O,
    input: &AuditPassInput,
) -> AuditPassOutput {
    let mut ctx = input.ctx.clone();
    let mut warnings = Vec::new();
    let tracker = RefCell::new(PassRunTracker::new(ctx.audit_id.clone()));

    if run_prepare_lsp_stage(ops, &mut ctx, &mut warnings).await || ops.is_cancelled() {
        return AuditPassOutput {
            runs: Vec::new(),
            findings: Vec::new(),
            next_finding_id: input.next_finding_id.max(1),
            cancelled: true,
            ..Default::default()
        };
    }

    let stage = run_review_stage(ops, &ctx, &tracker).await;
    let cancelled = ops.is_cancelled() || stage.cancelled;

    if let Some(planner_error) = stage.planner_error {
        return AuditPassOutput {
            runs: tracker.into_inner().runs,
            error_message: planner_error,
            warnings: if cancelled { Vec::new() } else { warnings },
            any_failed: true,
            next_finding_id: input.next_finding_id.max(1),
            cancelled,
            ..Default::default()
        };
    }

    let any_succeeded = stage
        .outcomes
        .iter()
        .any(|o| matches!(o, StepOutcome::Succeeded { .. }));
    let any_failed = stage
        .outcomes
        .iter()
        .any(|o| matches!(o, StepOutcome::Failed { .. }));

    let mut assembled = build_findings(&ctx, &stage.outcomes, input.next_finding_id, ops.now());
    if cancelled || !any_succeeded {
        let error_message = if any_failed && !any_succeeded {
            first_step_error(&stage.outcomes)
        } else {
            String::new()
        };
        return AuditPassOutput {
            runs: tracker.into_inner().runs,
            findings: if cancelled {
                Vec::new()
            } else {
                assembled.findings
            },
            summary_md: String::new(),
            error_message,
            warnings: if cancelled { Vec::new() } else { warnings },
            any_succeeded,
            any_failed,
            next_finding_id: assembled.next_finding_id,
            cancelled,
        };
    }

    let dedup = run_dedup_stage(ops, &ctx, &tracker, &mut assembled.findings).await;
    if let Some(warning) = dedup.warning {
        warnings.push(warning);
    }
    if dedup.cancelled || ops.is_cancelled() {
        return AuditPassOutput {
            runs: tracker.into_inner().runs,
            findings: Vec::new(),
            next_finding_id: assembled.next_finding_id,
            cancelled: true,
            ..Default::default()
        };
    }

    let verify = run_verify_stage(ops, &ctx, &tracker, &mut assembled.findings).await;
    warnings.extend(verify.warnings);
    if verify.cancelled || ops.is_cancelled() {
        return AuditPassOutput {
            runs: tracker.into_inner().runs,
            findings: Vec::new(),
            next_finding_id: assembled.next_finding_id,
            cancelled: true,
            ..Default::default()
        };
    }

    if verify.all_batches_failed {
        return AuditPassOutput {
            runs: tracker.into_inner().runs,
            findings: assembled.findings,
            summary_md: String::new(),
            error_message: verify.error_message,
            warnings,
            any_succeeded: false,
            any_failed: true,
            next_finding_id: assembled.next_finding_id,
            cancelled: false,
        };
    }

    finalize_and_rank_findings(&mut assembled.findings, ops.now());
    let summary_md = build_audit_summary(&assembled.findings);

    AuditPassOutput {
        runs: tracker.into_inner().runs,
        findings: assembled.findings,
        summary_md,
        error_message: verify.error_message,
        warnings,
        any_succeeded: true,
        any_failed,
        next_finding_id: assembled.next_finding_id,
        cancelled: false,
    }
}

async fn run_prepare_lsp_stage<O: AuditOps>(
    ops: &O,
    ctx: &mut ReviewActivityContext,
    warnings: &mut Vec<String>,
) -> bool {
    let req = LspWorkspacePrepareRequest {
        review_id: ctx.review_id.clone(),
        revision: ctx.revision,
        snapshot_key: ctx.snapshot_key.clone(),
        changed_files: Vec::new(),
        languages: ctx.gate.languages.clone(),
    };
    match ops.prepare_lsp_workspace(req).await {
        Ok(Some(resp)) => {
            ctx.lsp_workspace_ready = true;
            ctx.active_lsps = resp.active_lsps.clone();
            ctx.static_diagnostics_md = render_static_diagnostics_md(&resp);
            let mut added = 0usize;
            for warning in &resp.warnings {
                if added >= MAX_LSP_PREPARE_WARNINGS {
                    break;
                }
                let clean = sanitize_inline(warning, Some(MAX_LSP_WARNING_BYTES));
                if !clean.is_empty() {
                    warnings.push(format!("LSP prepare: {clean}"));
                    added += 1;
                }
            }
            ops.is_cancelled()
        }
        Ok(None) => ops.is_cancelled(),
        Err(AuditOpError::Cancelled) => true,
        Err(AuditOpError::Failed(error)) => {
            let clean = sanitize_inline(&error, Some(MAX_LSP_WARNING_BYTES));
            warnings.push(format!("LSP prepare unavailable: {clean}"));
            ops.is_cancelled()
        }
    }
}

fn first_step_error(outcomes: &[StepOutcome]) -> String {
    outcomes
        .iter()
        .find_map(|o| match o {
            StepOutcome::Failed { error, .. } if !error.trim().is_empty() => Some(error.clone()),
            _ => None,
        })
        .unwrap_or_else(|| "all reviewer steps failed".to_string())
}

fn emit_progress<O: AuditOps>(
    ops: &O,
    tracker: &RefCell<PassRunTracker>,
    update: impl FnOnce(&mut PassRunTracker, DateTime<Utc>) -> AuditProgress,
) {
    let progress = update(&mut tracker.borrow_mut(), ops.now());
    ops.emit_progress(progress);
}

async fn run_dedup_stage<O: AuditOps>(
    ops: &O,
    ctx: &ReviewActivityContext,
    tracker: &RefCell<PassRunTracker>,
    findings: &mut [ReviewFinding],
) -> DedupStageResult {
    if findings.len() < 2 {
        emit_progress(ops, tracker, |t, now| {
            t.mark_skipped(
                ReviewStep::Deduplicator,
                "fewer than 2 findings to deduplicate",
                now,
            );
            t.progress(true)
        });
        return DedupStageResult::default();
    }

    let mut dedup_ctx = ctx.clone();
    dedup_ctx.lsp_workspace_ready = false;
    dedup_ctx.active_lsps = Vec::new();
    dedup_ctx.static_diagnostics_md = String::new();
    let dedup_input = DeduplicateInput {
        ctx: dedup_ctx,
        findings: findings.to_vec(),
    };
    let warning = match check_payload_gate("Deduplicator", &dedup_input, GateAction::SkipActivity) {
        PayloadGate::Ok => None,
        PayloadGate::Warn(msg) => Some(msg),
        PayloadGate::Exceeded(msg) => {
            emit_progress(ops, tracker, |t, now| {
                t.mark_skipped(
                    ReviewStep::Deduplicator,
                    "payload exceeds 1.50 MiB gate",
                    now,
                );
                t.progress(true)
            });
            return DedupStageResult {
                cancelled: false,
                warning: Some(msg),
            };
        }
    };

    emit_progress(ops, tracker, |t, now| {
        t.mark_running(ReviewStep::Deduplicator, "Deduplicating findings", now)
    });

    match ops.deduplicate_findings(dedup_input).await {
        Ok(out) => {
            if ops.is_cancelled() {
                return DedupStageResult {
                    cancelled: true,
                    warning: None,
                };
            }
            let at = ops.now();
            if let DeduplicateOutcome::Succeeded { output: dedup, .. } = &out {
                apply_deduplication_output(findings, dedup, at);
            }
            let progress = tracker.borrow_mut().record_dedup(&out, at);
            ops.emit_progress(progress);
            DedupStageResult {
                cancelled: false,
                warning,
            }
        }
        Err(AuditOpError::Cancelled) => DedupStageResult {
            cancelled: true,
            warning: None,
        },
        Err(AuditOpError::Failed(error)) => {
            // Deduplication failure is non-fatal: continue directly to verification with all findings.
            emit_progress(ops, tracker, |t, now| {
                t.mark_failed(ReviewStep::Deduplicator, &error, StepTimes::default(), now)
            });
            DedupStageResult {
                cancelled: false,
                warning,
            }
        }
    }
}

async fn run_verify_stage<O: AuditOps>(
    ops: &O,
    ctx: &ReviewActivityContext,
    tracker: &RefCell<PassRunTracker>,
    findings: &mut [ReviewFinding],
) -> VerifyStageResult {
    let batches = build_verifier_batches(findings);
    if batches.is_empty() {
        return VerifyStageResult::default();
    }

    let mut pending: Vec<PreparedVerifierBatch> = batches
        .into_iter()
        .map(|plan| {
            let batch_findings: Vec<ReviewFinding> = plan
                .finding_ids
                .iter()
                .filter_map(|id| findings.iter().find(|f| f.id == *id).cloned())
                .collect();
            PreparedVerifierBatch {
                plan,
                findings: batch_findings,
            }
        })
        .collect();

    let mut completed: Vec<CompletedVerifierBatch> = Vec::with_capacity(pending.len());
    let mut warnings: Vec<String> = Vec::new();
    let mut gated_batches = 0usize;

    while !pending.is_empty() {
        if ops.is_cancelled() {
            return VerifyStageResult {
                cancelled: true,
                ..Default::default()
            };
        }
        let split_at = pending.len().min(MAX_PARALLEL_VERIFIERS);
        let rest = pending.split_off(split_at);
        let wave = std::mem::replace(&mut pending, rest);

        let mut runnable = Vec::with_capacity(wave.len());
        for item in wave {
            let batch_index = item.plan.batch_index;
            let key = verifier_node_key(batch_index);
            let label = verifier_label(batch_index);
            let batch_input = VerifyBatchInput {
                ctx: ctx.clone(),
                batch_index,
                findings: item.findings,
            };
            let gate_label = format!("Verifier batch #{batch_index}");
            match check_payload_gate(&gate_label, &batch_input, GateAction::SkipActivity) {
                PayloadGate::Ok => {}
                PayloadGate::Warn(msg) => warnings.push(msg),
                PayloadGate::Exceeded(msg) => {
                    gated_batches += 1;
                    warnings.push(msg);
                    emit_progress(ops, tracker, |t, now| {
                        t.mark_skipped_key(
                            NodeSpec {
                                key: &key,
                                step: ReviewStep::Verifier,
                                label: &label,
                            },
                            "payload exceeds 1.50 MiB gate",
                            now,
                        );
                        t.progress(true)
                    });
                    mark_batch_unverified(findings, &item.plan.finding_ids, ops.now());
                    continue;
                }
            }
            let stage_msg = format!("Verifying batch #{batch_index}");
            emit_progress(ops, tracker, |t, now| {
                t.mark_running_key(
                    NodeSpec {
                        key: &key,
                        step: ReviewStep::Verifier,
                        label: &label,
                    },
                    &stage_msg,
                    now,
                )
            });
            runnable.push((item.plan, batch_input));
        }

        let futs = runnable.into_iter().map(|(plan, batch_input)| async move {
            let batch_index = plan.batch_index;
            let finding_count = batch_input.findings.len();
            let res = ops.verify_findings(batch_input).await;
            let outcome = match res {
                Ok(out) => Some(out),
                Err(AuditOpError::Cancelled) => None,
                Err(AuditOpError::Failed(error)) => Some(VerifyBatchOutcome::Failed {
                    batch_index,
                    error,
                    started_at: None,
                    finished_at: None,
                }),
            };
            if let Some(ref out) = outcome {
                emit_progress(ops, tracker, |t, now| {
                    t.record_verifier_batch(batch_index, finding_count, out, now)
                });
            }
            CompletedVerifierBatch { plan, outcome }
        });

        let wave_done = join_all(futs).await;
        if wave_done.iter().any(|c| c.outcome.is_none()) || ops.is_cancelled() {
            return VerifyStageResult {
                cancelled: true,
                ..Default::default()
            };
        }
        completed.extend(wave_done);
    }

    let at = ops.now();
    let mut succeeded_batches = 0usize;
    let mut first_error = String::new();

    for done in completed {
        match done.outcome {
            None => {
                return VerifyStageResult {
                    cancelled: true,
                    ..Default::default()
                };
            }
            Some(VerifyBatchOutcome::Succeeded { output, .. }) => {
                succeeded_batches += 1;
                apply_verifier_batch_verdicts(findings, &done.plan.finding_ids, &output, at);
            }
            Some(VerifyBatchOutcome::Failed { error, .. }) => {
                if first_error.is_empty() && !error.trim().is_empty() {
                    first_error = error;
                }
                mark_batch_unverified(findings, &done.plan.finding_ids, at);
            }
        }
    }

    if succeeded_batches == 0 && gated_batches == 0 {
        return VerifyStageResult {
            all_batches_failed: true,
            error_message: if first_error.is_empty() {
                "all verifier batches failed".to_string()
            } else {
                first_error
            },
            cancelled: false,
            warnings,
        };
    }

    VerifyStageResult {
        error_message: first_error,
        warnings,
        ..Default::default()
    }
}

fn mark_batch_unverified(findings: &mut [ReviewFinding], ids: &[i64], now: DateTime<Utc>) {
    for finding in findings {
        if ids.contains(&finding.id) {
            finding.verification_status = FindingVerificationStatus::Unverified;
            finding.updated_at = now;
        }
    }
}

async fn run_review_stage<O: AuditOps>(
    ops: &O,
    ctx: &ReviewActivityContext,
    tracker: &RefCell<PassRunTracker>,
) -> ReviewStageResult {
    if ctx.gate.tiny_diff {
        return run_general_stage(ops, ctx, tracker).await;
    }

    emit_progress(ops, tracker, |t, now| {
        t.mark_running(ReviewStep::Planner, "Planning specialist graph", now)
    });

    let plan = match ops.plan_review(PlanReviewInput { ctx: ctx.clone() }).await {
        Ok(plan) => plan,
        Err(AuditOpError::Cancelled) => {
            return ReviewStageResult {
                cancelled: true,
                ..Default::default()
            };
        }
        Err(AuditOpError::Failed(error)) => {
            emit_progress(ops, tracker, |t, now| {
                t.mark_failed(ReviewStep::Planner, &error, StepTimes::default(), now)
            });
            return ReviewStageResult {
                planner_error: Some(error),
                ..Default::default()
            };
        }
    };

    if ops.is_cancelled() {
        return ReviewStageResult {
            cancelled: true,
            ..Default::default()
        };
    }

    emit_progress(ops, tracker, |t, now| t.record_plan(&plan, now));

    if plan.steps.is_empty() {
        return run_general_stage(ops, ctx, tracker).await;
    }

    let futs = plan.steps.iter().map(|sp| async {
        let step = sp.lens.to_step();
        emit_progress(ops, tracker, |t, now| t.mark_running(step, "Running", now));
        let res = ops
            .review_specialist(
                sp.lens,
                SpecialistReviewInput {
                    ctx: ctx.clone(),
                    focus_bullets: sp.focus_bullets.clone(),
                    assigned_skills: sp.assigned_skills.clone(),
                },
            )
            .await;
        let outcome = unwrap_step_result(step, res)?;
        emit_progress(ops, tracker, |t, now| t.record_step(&outcome, now));
        Some(outcome)
    });

    let joined = join_all(futs).await;
    let mut outcomes = Vec::with_capacity(joined.len());
    let mut cancelled = false;
    for item in joined {
        match item {
            Some(outcome) => outcomes.push(outcome),
            None => cancelled = true,
        }
    }
    ReviewStageResult {
        outcomes,
        planner_error: None,
        cancelled,
    }
}

async fn run_general_stage<O: AuditOps>(
    ops: &O,
    ctx: &ReviewActivityContext,
    tracker: &RefCell<PassRunTracker>,
) -> ReviewStageResult {
    emit_progress(ops, tracker, |t, now| {
        t.mark_running(ReviewStep::General, "Running general review", now)
    });
    let res = ops
        .review_general(GeneralReviewInput { ctx: ctx.clone() })
        .await;
    match unwrap_step_result(ReviewStep::General, res) {
        Some(outcome) => {
            emit_progress(ops, tracker, |t, now| t.record_step(&outcome, now));
            ReviewStageResult {
                outcomes: vec![outcome],
                planner_error: None,
                cancelled: false,
            }
        }
        None => ReviewStageResult {
            cancelled: true,
            ..Default::default()
        },
    }
}

fn unwrap_step_result(
    step: ReviewStep,
    res: Result<StepOutcome, AuditOpError>,
) -> Option<StepOutcome> {
    match res {
        Ok(outcome) => Some(outcome),
        Err(AuditOpError::Cancelled) => None,
        Err(AuditOpError::Failed(error)) => Some(StepOutcome::Failed {
            step,
            error,
            started_at: None,
            finished_at: None,
        }),
    }
}

struct AssembledFindings {
    findings: Vec<ReviewFinding>,
    next_finding_id: i64,
}

fn build_findings(
    ctx: &ReviewActivityContext,
    outcomes: &[StepOutcome],
    first_id: i64,
    now: DateTime<Utc>,
) -> AssembledFindings {
    let mut next_id = first_id.max(1);
    let mut findings = Vec::new();
    for outcome in outcomes {
        let StepOutcome::Succeeded {
            step,
            findings: raw,
            ..
        } = outcome
        else {
            continue;
        };
        let node_key = step.node_key();
        for vf in raw {
            let id = next_id;
            next_id += 1;
            findings.push(ReviewFinding {
                id,
                audit_id: ctx.audit_id.clone(),
                review_id: ctx.review_id.clone(),
                revision: ctx.revision,
                node_key: node_key.to_string(),
                found_by_nodes: vec![node_key.to_string()],
                anchor_verified: Some(vf.anchor_verified),
                duplicate_of_id: None,
                severity: vf.severity,
                original_severity: None,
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
                verification_status: FindingVerificationStatus::Pending,
                verifier_note: String::new(),
                human_decision: ReviewFindingHumanDecision::Pending,
                fixed_in_revision: 0,
                created_at: now,
                updated_at: now,
            });
        }
    }
    AssembledFindings {
        findings,
        next_finding_id: next_id,
    }
}
