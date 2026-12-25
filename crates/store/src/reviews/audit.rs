//! Audit creation, result persistence, retry/CAS transitions, and prompt registration.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Utc};
use krakozhia_protocol::audit::{
    ReviewAudit, ReviewAuditGraphEdge, ReviewAuditMode, ReviewAuditNodeKind, ReviewAuditRun,
    ReviewAuditRunStatus, ReviewAuditStatus, ReviewStep, ReviewerScope, StartAuditRequest,
    SynthesizerOutput,
};
use krakozhia_protocol::finding::{
    ReviewFinding, ReviewFindingHumanDecision, ReviewFindingTriageStatus,
};
use krakozhia_protocol::review::ReviewStatus;

use super::model::{
    AuditTransitionResult, CreateAuditResult, RecordedPrompt, ResetStepResult, ReviewState,
    SaveAuditResultInput, StoredAudit, StoredPromptRecord, is_protected_finding, to_audit_detail,
};
use crate::{StoreError, generate_prefixed_id, normalize_string_list, sanitize_audit_error};

const MAX_STAGE_MESSAGE_CHARS: usize = 400;

impl ReviewState {
    /// Creates a new audit record with deterministic initial runs for `scope`.
    pub fn create_audit(
        &mut self,
        req: &StartAuditRequest,
        scope: ReviewerScope,
        tiny_diff: bool,
        only_if_first: bool,
        now: DateTime<Utc>,
    ) -> Result<CreateAuditResult, StoreError> {
        if self.review.status == ReviewStatus::Archived {
            return Err(StoreError::Conflict(
                "cannot start audit on an archived review".to_string(),
            ));
        }
        let target_rev = if req.revision > 0 {
            req.revision
        } else {
            self.review.current_revision
        };
        if !self
            .revisions
            .iter()
            .any(|r| r.revision.revision == target_rev)
        {
            return Err(StoreError::NotFound(format!(
                "revision {target_rev} not found on review {}",
                self.review.id
            )));
        }
        if req.mode == ReviewAuditMode::Delta {
            if req.base_revision <= 0 || req.base_revision >= target_rev {
                return Err(StoreError::InvalidArgument(
                    "delta audit requires base_revision in 1..revision".to_string(),
                ));
            }
            if !self
                .revisions
                .iter()
                .any(|r| r.revision.revision == req.base_revision)
            {
                return Err(StoreError::NotFound(format!(
                    "base revision {} not found on review {}",
                    req.base_revision, self.review.id
                )));
            }
        }
        if only_if_first && self.audits.iter().any(|a| a.audit.revision == target_rev) {
            return Ok(CreateAuditResult {
                created: false,
                detail: None,
                prior_sessions: BTreeMap::new(),
                first_finding_id: self.next_finding_id,
            });
        }

        let prior_sessions = self.collect_prior_sessions(target_rev);
        let audit_id = generate_prefixed_id("aud_");
        let workflow_id = format!("review-audit-{audit_id}");
        let mut runs = Vec::new();
        let mut edges = Vec::new();
        if scope.includes_codex() {
            runs.push(self.new_run(
                &audit_id,
                ReviewStep::Codex,
                ReviewAuditRunStatus::Queued,
                now,
            ));
        }
        if scope.includes_agy() {
            let entry_step = if tiny_diff {
                ReviewStep::General
            } else {
                ReviewStep::Planner
            };
            runs.push(self.new_run(&audit_id, entry_step, ReviewAuditRunStatus::Queued, now));
            runs.push(self.new_run(
                &audit_id,
                ReviewStep::Synthesizer,
                ReviewAuditRunStatus::Queued,
                now,
            ));
            if tiny_diff {
                edges.push(ReviewAuditGraphEdge {
                    from_node: ReviewStep::General.node_key().to_string(),
                    to_node: ReviewStep::Synthesizer.node_key().to_string(),
                    label: String::new(),
                    style: "solid".to_string(),
                });
            }
            if scope.includes_codex() {
                edges.push(ReviewAuditGraphEdge {
                    from_node: ReviewStep::Codex.node_key().to_string(),
                    to_node: ReviewStep::Synthesizer.node_key().to_string(),
                    label: String::new(),
                    style: "solid".to_string(),
                });
            }
        }

        let stored = StoredAudit {
            audit: ReviewAudit {
                id: audit_id.clone(),
                review_id: self.review.id.clone(),
                revision: target_rev,
                mode: req.mode,
                base_revision: req.base_revision,
                reviewer_scope: scope,
                workflow_id,
                workflow_run_id: String::new(),
                status: ReviewAuditStatus::Queued,
                triage_summary_md: String::new(),
                error_message: String::new(),
                graph_edges: edges,
                created_at: now,
                updated_at: now,
            },
            runs,
            findings: Vec::new(),
            prompts: Vec::new(),
        };
        let detail = to_audit_detail(&stored);
        let first_finding_id = self.next_finding_id;
        self.audits.push(stored);
        self.review.updated_at = now;
        Ok(CreateAuditResult {
            created: true,
            detail: Some(detail),
            prior_sessions,
            first_finding_id,
        })
    }

    /// Sets the Temporal workflow run ID if it changed.
    pub fn set_audit_workflow_run(
        &mut self,
        audit_id: &str,
        run_id: &str,
    ) -> Result<bool, StoreError> {
        let audit = self.audit_mut(audit_id)?;
        let clean = run_id.trim();
        if audit.audit.workflow_run_id == clean {
            return Ok(false);
        }
        audit.audit.workflow_run_id = clean.to_string();
        Ok(true)
    }

    /// Cancels an audit unless it is already terminal.
    pub fn cancel_audit(
        &mut self,
        audit_id: &str,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<AuditTransitionResult, StoreError> {
        let stored = self.audit_mut(audit_id)?;
        let changed = cancel_stored_audit(stored, reason, now);
        let detail = to_audit_detail(stored);
        if changed {
            self.review.updated_at = now;
        }
        Ok(AuditTransitionResult { detail, changed })
    }

    /// Saves full or single-step retry workflow results idempotently.
    pub fn save_audit_result(
        &mut self,
        input: &SaveAuditResultInput,
        now: DateTime<Utc>,
    ) -> Result<AuditTransitionResult, StoreError> {
        let audit_idx = self.audit_index(&input.audit_id)?;
        {
            let status = self.audits[audit_idx].audit.status;
            if status == ReviewAuditStatus::Cancelled
                || !matches!(
                    status,
                    ReviewAuditStatus::Queued | ReviewAuditStatus::Reviewing
                )
            {
                return Ok(AuditTransitionResult {
                    detail: to_audit_detail(&self.audits[audit_idx]),
                    changed: false,
                });
            }
        }

        let mut next_run_id = self.next_run_id;
        let mut next_finding_id = self.next_finding_id;
        let mut next_prompt_id = self.next_prompt_id;
        let review_id = self.review.id.clone();

        let stored = &mut self.audits[audit_idx];
        let audit_id = stored.audit.id.clone();
        let revision = stored.audit.revision;
        let scope = stored.audit.reviewer_scope;

        if let Some(plan) = &input.plan {
            let run = upsert_run(stored, &mut next_run_id, ReviewStep::Planner, now);
            run.status = ReviewAuditRunStatus::Completed;
            run.stage_message = if plan.used_fallback {
                "Fallback plan".to_string()
            } else {
                "Completed".to_string()
            };
            run.summary_md = plan.summary.trim().to_string();
            run.error_message = sanitize_audit_error(&plan.error_message);
            apply_run_timing(
                run,
                &plan.session_id,
                plan.started_at,
                plan.finished_at,
                now,
            );
            if !plan.prompt_key.trim().is_empty() {
                register_prompt(
                    stored,
                    &mut next_prompt_id,
                    ReviewStep::Planner,
                    &plan.prompt_key,
                    0,
                    now,
                );
            }

            let mut edges = Vec::new();
            if scope.includes_codex() && scope.includes_agy() {
                edges.push(edge(ReviewStep::Codex, ReviewStep::Synthesizer));
            }
            for item in &plan.planned {
                let step = item.lens.to_step();
                let run = upsert_run(stored, &mut next_run_id, step, now);
                run.focus_md = item.focus_bullets.join("\n");
                run.target_bundles = item.target_bundles.clone();
                run.assigned_skills = item.assigned_skills.clone();
                edges.push(edge(ReviewStep::Planner, step));
                edges.push(edge(step, ReviewStep::Synthesizer));
            }
            for item in &plan.skipped {
                let step = item.lens.to_step();
                let run = upsert_run(stored, &mut next_run_id, step, now);
                run.status = ReviewAuditRunStatus::Skipped;
                run.stage_message = "Skipped".to_string();
                run.skip_reason = item.reason.trim().to_string();
                run.finished_at = Some(now);
                run.updated_at = now;
            }
            if plan.planned.is_empty() && input.steps.iter().any(|s| s.step == ReviewStep::General)
            {
                edges.push(edge(ReviewStep::Planner, ReviewStep::General));
                edges.push(edge(ReviewStep::General, ReviewStep::Synthesizer));
            }
            stored.audit.graph_edges = edges;
        }

        let updated_steps: HashSet<ReviewStep> = input.steps.iter().map(|s| s.step).collect();
        if input.is_single_step_retry {
            stored.findings.retain(|f| {
                let Ok(step) = ReviewStep::from_node_key(&f.node_key) else {
                    return true;
                };
                !updated_steps.contains(&step) || is_protected_finding(f)
            });
        } else if !updated_steps.is_empty() {
            stored.findings.retain(|f| {
                let Ok(step) = ReviewStep::from_node_key(&f.node_key) else {
                    return true;
                };
                !updated_steps.contains(&step)
            });
        }

        let mut local_to_db: HashMap<i64, i64> = HashMap::new();
        let mut next_local_id = input.first_finding_id.max(1);
        for step_res in &input.steps {
            let run = upsert_run(stored, &mut next_run_id, step_res.step, now);
            run.status = if step_res.succeeded {
                ReviewAuditRunStatus::Completed
            } else {
                ReviewAuditRunStatus::Failed
            };
            run.stage_message = if step_res.succeeded {
                "Completed".to_string()
            } else {
                "Failed".to_string()
            };
            run.error_message = if step_res.succeeded {
                String::new()
            } else {
                sanitize_audit_error(&step_res.error_message)
            };
            run.raw_finding_count = step_res.findings.len() as i32;
            apply_run_timing(
                run,
                &step_res.session_id,
                step_res.started_at,
                step_res.finished_at,
                now,
            );
            if !step_res.prompt_key.trim().is_empty() {
                register_prompt(
                    stored,
                    &mut next_prompt_id,
                    step_res.step,
                    &step_res.prompt_key,
                    0,
                    now,
                );
            }
            for rec in &step_res.findings {
                let db_id = next_finding_id;
                next_finding_id += 1;
                local_to_db.insert(next_local_id, db_id);
                next_local_id += 1;
                stored.findings.push(ReviewFinding {
                    id: db_id,
                    audit_id: audit_id.clone(),
                    review_id: review_id.clone(),
                    revision,
                    reviewer: rec.step.reviewer().to_string(),
                    node_key: rec.step.node_key().to_string(),
                    found_by_nodes: vec![rec.step.node_key().to_string()],
                    anchor_verified: Some(rec.finding.anchor_verified),
                    duplicate_of_id: None,
                    severity: rec.finding.severity,
                    likelihood: rec.finding.likelihood,
                    category: rec.finding.category,
                    file_path: rec.finding.file_path.clone(),
                    side: rec.finding.side,
                    start_line: rec.finding.start_line,
                    end_line: rec.finding.end_line,
                    code_snippet: rec.finding.code_snippet.clone(),
                    title: rec.finding.title.clone(),
                    body_md: rec.finding.body_md.clone(),
                    trigger_md: rec.finding.trigger_md.clone(),
                    suggested_fix_md: rec.finding.suggested_fix_md.clone(),
                    references: rec.finding.references.clone(),
                    triage_status: ReviewFindingTriageStatus::Pending,
                    main_agent_note: String::new(),
                    human_decision: ReviewFindingHumanDecision::Pending,
                    fixed_in_revision: 0,
                    created_at: now,
                    updated_at: now,
                });
            }
        }

        if let Some(synth) = &input.synthesis {
            let run = upsert_run(stored, &mut next_run_id, ReviewStep::Synthesizer, now);
            apply_run_timing(
                run,
                &synth.session_id,
                synth.started_at,
                synth.finished_at,
                now,
            );
            if let Some(reason) = synth
                .skipped_reason
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                run.status = ReviewAuditRunStatus::Skipped;
                run.stage_message = "Skipped".to_string();
                run.skip_reason = reason.trim().to_string();
                run.error_message = String::new();
            } else if !synth.error_message.trim().is_empty() {
                run.status = ReviewAuditRunStatus::Failed;
                run.stage_message = "Failed".to_string();
                run.error_message = sanitize_audit_error(&synth.error_message);
            } else if let Some(out) = &synth.output {
                if !out.failed_message.trim().is_empty() {
                    run.status = ReviewAuditRunStatus::Failed;
                    run.stage_message = "Failed".to_string();
                    run.summary_md = out.summary_md.trim().to_string();
                    run.error_message = sanitize_audit_error(&out.failed_message);
                } else {
                    run.status = ReviewAuditRunStatus::Completed;
                    run.stage_message = "Completed".to_string();
                    run.summary_md = out.summary_md.trim().to_string();
                    run.error_message = String::new();
                    apply_synthesis_to_findings(&mut stored.findings, out, &local_to_db, now);
                }
            }
            if !synth.prompt_key.trim().is_empty() {
                register_prompt(
                    stored,
                    &mut next_prompt_id,
                    ReviewStep::Synthesizer,
                    &synth.prompt_key,
                    0,
                    now,
                );
            }
        }

        let mut producer_completed = 0usize;
        let mut failed_producers = Vec::new();
        for run in &stored.runs {
            if matches!(
                run.node_kind,
                ReviewAuditNodeKind::Reviewer | ReviewAuditNodeKind::Specialist
            ) {
                match run.status {
                    ReviewAuditRunStatus::Completed => producer_completed += 1,
                    ReviewAuditRunStatus::Failed => failed_producers.push(run.node_key.clone()),
                    _ => {}
                }
            }
        }

        if let Some(err) = input
            .terminal_error
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            stored.audit.status = ReviewAuditStatus::Failed;
            stored.audit.error_message = sanitize_audit_error(err);
        } else if !failed_producers.is_empty() && producer_completed == 0 {
            stored.audit.status = ReviewAuditStatus::Failed;
            stored.audit.error_message = format!("failed steps: {}", failed_producers.join(", "));
        } else {
            stored.audit.status = ReviewAuditStatus::AwaitingTriage;
            stored.audit.error_message = if failed_producers.is_empty() {
                String::new()
            } else {
                format!("partial failures: {}", failed_producers.join(", "))
            };
        }
        stored.audit.updated_at = now;
        let detail = to_audit_detail(stored);

        self.next_run_id = next_run_id;
        self.next_finding_id = next_finding_id;
        self.next_prompt_id = next_prompt_id;
        self.review.updated_at = now;
        Ok(AuditTransitionResult {
            detail,
            changed: true,
        })
    }

    /// Resets a failed retryable step to `queued` and moves the audit back to `reviewing`.
    pub fn reset_step_for_retry(
        &mut self,
        audit_id: &str,
        step: ReviewStep,
        now: DateTime<Utc>,
    ) -> Result<ResetStepResult, StoreError> {
        if !step.is_retryable() {
            return Err(StoreError::InvalidArgument(format!(
                "step \"{}\" cannot be retried",
                step.node_key()
            )));
        }
        let first_finding_id = self.next_finding_id;
        let stored = self.audit_mut(audit_id)?;
        if !matches!(
            stored.audit.status,
            ReviewAuditStatus::AwaitingTriage
                | ReviewAuditStatus::AwaitingHuman
                | ReviewAuditStatus::Failed
        ) {
            return Err(StoreError::Conflict(format!(
                "cannot retry step while audit status is \"{}\"",
                stored.audit.status.as_str()
            )));
        }
        let node_key = step.node_key();
        let Some(run) = stored.runs.iter_mut().find(|r| r.node_key == node_key) else {
            return Err(StoreError::NotFound(format!(
                "step \"{node_key}\" not found on audit \"{audit_id}\""
            )));
        };
        if run.status != ReviewAuditRunStatus::Failed {
            return Err(StoreError::Conflict(format!(
                "step \"{node_key}\" cannot be retried from status \"{}\"",
                run.status.as_str()
            )));
        }

        let previous_audit_status = stored.audit.status;
        let previous_audit_error = stored.audit.error_message.clone();
        let previous_run_error = run.error_message.clone();
        let prior_session_id = run.session_id.clone();
        let focus_bullets: Vec<String> = run
            .focus_md
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        let target_bundles = run.target_bundles.clone();
        let assigned_skills = run.assigned_skills.clone();

        run.status = ReviewAuditRunStatus::Queued;
        run.stage_message = "Queued".to_string();
        run.error_message = String::new();
        run.finished_at = None;
        run.updated_at = now;

        stored.audit.status = ReviewAuditStatus::Reviewing;
        stored.audit.error_message = String::new();
        stored.audit.updated_at = now;

        let preserved_findings = stored
            .findings
            .iter()
            .filter(|f| f.node_key != node_key || is_protected_finding(f))
            .cloned()
            .collect();
        let detail = to_audit_detail(stored);
        self.review.updated_at = now;
        Ok(ResetStepResult {
            detail,
            previous_audit_status,
            previous_audit_error,
            previous_run_error,
            prior_session_id,
            focus_bullets,
            target_bundles,
            assigned_skills,
            first_finding_id,
            preserved_findings,
        })
    }

    /// Reverts a step retry using a CAS check (`audit == reviewing && run == queued`).
    pub fn revert_step_retry(
        &mut self,
        audit_id: &str,
        step: ReviewStep,
        previous_audit_status: ReviewAuditStatus,
        previous_audit_error: &str,
        previous_run_error: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, StoreError> {
        let stored = self.audit_mut(audit_id)?;
        if stored.audit.status != ReviewAuditStatus::Reviewing {
            return Ok(false);
        }
        let Some(run) = stored
            .runs
            .iter_mut()
            .find(|r| r.node_key == step.node_key())
        else {
            return Ok(false);
        };
        if run.status != ReviewAuditRunStatus::Queued {
            return Ok(false);
        }
        run.status = ReviewAuditRunStatus::Failed;
        run.stage_message = "Failed".to_string();
        run.error_message = previous_run_error.to_string();
        run.updated_at = now;
        stored.audit.status = previous_audit_status;
        stored.audit.error_message = previous_audit_error.to_string();
        stored.audit.updated_at = now;
        self.review.updated_at = now;
        Ok(true)
    }

    /// Records a RustFS prompt archive key idempotently for `(step, phase, artifact_key)`.
    pub fn record_prompt_key(
        &mut self,
        audit_id: &str,
        step: ReviewStep,
        artifact_key: &str,
        explicit_attempt: i32,
        now: DateTime<Utc>,
    ) -> Result<RecordedPrompt, StoreError> {
        let clean_key = artifact_key.trim();
        if clean_key.is_empty() {
            return Err(StoreError::InvalidArgument(
                "artifact_key is required".to_string(),
            ));
        }
        let mut next_prompt_id = self.next_prompt_id;
        let stored = self.audit_mut(audit_id)?;
        let (record, inserted) = register_prompt(
            stored,
            &mut next_prompt_id,
            step,
            clean_key,
            explicit_attempt,
            now,
        );
        self.next_prompt_id = next_prompt_id;
        if inserted {
            self.review.updated_at = now;
        }
        Ok(RecordedPrompt { record, inserted })
    }

    fn collect_prior_sessions(&self, target_rev: i32) -> BTreeMap<String, String> {
        let mut sessions = BTreeMap::new();
        for stored in &self.audits {
            if stored.audit.revision > target_rev {
                continue;
            }
            for run in &stored.runs {
                if !run.session_id.is_empty() {
                    sessions.insert(run.node_key.clone(), run.session_id.clone());
                }
            }
        }
        sessions
    }

    fn new_run(
        &mut self,
        audit_id: &str,
        step: ReviewStep,
        status: ReviewAuditRunStatus,
        now: DateTime<Utc>,
    ) -> ReviewAuditRun {
        let id = self.next_run_id;
        self.next_run_id += 1;
        ReviewAuditRun {
            id,
            audit_id: audit_id.to_string(),
            reviewer: step.reviewer().to_string(),
            node_key: step.node_key().to_string(),
            node_kind: step.node_kind(),
            label: step.label().to_string(),
            model: step.model().to_string(),
            reasoning_effort: step.reasoning_effort().to_string(),
            focus_md: String::new(),
            target_bundles: Vec::new(),
            assigned_skills: Vec::new(),
            raw_finding_count: 0,
            skip_reason: String::new(),
            status,
            stage_message: status.as_str().to_string(),
            session_id: String::new(),
            summary_md: String::new(),
            error_message: String::new(),
            has_prompt: false,
            started_at: None,
            finished_at: None,
            updated_at: now,
        }
    }
}

pub(super) fn cancel_stored_audit(
    stored: &mut StoredAudit,
    reason: &str,
    now: DateTime<Utc>,
) -> bool {
    if stored.audit.status.is_terminal() {
        return false;
    }
    let msg = sanitize_audit_error(reason);
    stored.audit.status = ReviewAuditStatus::Cancelled;
    stored.audit.error_message = msg.clone();
    stored.audit.updated_at = now;
    for run in &mut stored.runs {
        if !run.status.is_terminal() {
            run.status = ReviewAuditRunStatus::Cancelled;
            run.stage_message = truncate_chars(&msg, MAX_STAGE_MESSAGE_CHARS);
            run.finished_at = Some(now);
            run.updated_at = now;
        }
    }
    true
}

fn upsert_run<'a>(
    stored: &'a mut StoredAudit,
    next_run_id: &mut i64,
    step: ReviewStep,
    now: DateTime<Utc>,
) -> &'a mut ReviewAuditRun {
    let node_key = step.node_key();
    if let Some(pos) = stored.runs.iter().position(|r| r.node_key == node_key) {
        return &mut stored.runs[pos];
    }
    let id = *next_run_id;
    *next_run_id += 1;
    stored.runs.push(ReviewAuditRun {
        id,
        audit_id: stored.audit.id.clone(),
        reviewer: step.reviewer().to_string(),
        node_key: node_key.to_string(),
        node_kind: step.node_kind(),
        label: step.label().to_string(),
        model: step.model().to_string(),
        reasoning_effort: step.reasoning_effort().to_string(),
        focus_md: String::new(),
        target_bundles: Vec::new(),
        assigned_skills: Vec::new(),
        raw_finding_count: 0,
        skip_reason: String::new(),
        status: ReviewAuditRunStatus::Queued,
        stage_message: "Queued".to_string(),
        session_id: String::new(),
        summary_md: String::new(),
        error_message: String::new(),
        has_prompt: false,
        started_at: None,
        finished_at: None,
        updated_at: now,
    });
    let last = stored.runs.len() - 1;
    &mut stored.runs[last]
}

fn apply_run_timing(
    run: &mut ReviewAuditRun,
    session_id: &str,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) {
    let sid = session_id.trim();
    if !sid.is_empty() {
        run.session_id = sid.to_string();
    }
    run.started_at = started_at.or(run.started_at).or(Some(now));
    run.finished_at = finished_at.or(Some(now));
    run.updated_at = now;
}

fn register_prompt(
    stored: &mut StoredAudit,
    next_prompt_id: &mut i64,
    step: ReviewStep,
    artifact_key: &str,
    explicit_attempt: i32,
    now: DateTime<Utc>,
) -> (StoredPromptRecord, bool) {
    let node_key = step.node_key();
    let phase = step.prompt_phase();
    if let Some(existing) = stored
        .prompts
        .iter()
        .find(|p| p.node_key == node_key && p.phase == phase && p.artifact_key == artifact_key)
    {
        return (existing.clone(), false);
    }
    let max_attempt = stored
        .prompts
        .iter()
        .filter(|p| p.node_key == node_key && p.phase == phase)
        .map(|p| p.attempt)
        .max()
        .unwrap_or(0);
    let attempt = (max_attempt + 1).max(explicit_attempt.max(1));
    let id = *next_prompt_id;
    *next_prompt_id += 1;
    let rec = StoredPromptRecord {
        id,
        audit_id: stored.audit.id.clone(),
        node_key: node_key.to_string(),
        attempt,
        phase,
        artifact_key: artifact_key.to_string(),
        created_at: now,
    };
    stored.prompts.push(rec.clone());
    if let Some(run) = stored.runs.iter_mut().find(|r| r.node_key == node_key) {
        run.has_prompt = true;
    }
    (rec, true)
}

fn apply_synthesis_to_findings(
    findings: &mut [ReviewFinding],
    output: &SynthesizerOutput,
    local_to_db: &HashMap<i64, i64>,
    now: DateTime<Utc>,
) {
    let resolve = |id: i64| local_to_db.get(&id).copied().unwrap_or(id);
    let mut by_id: HashMap<i64, usize> = findings
        .iter()
        .enumerate()
        .map(|(idx, f)| (f.id, idx))
        .collect();
    let mut canonical_roots: HashSet<i64> = HashSet::new();
    let mut dup_of: HashMap<i64, i64> = HashMap::new();
    let mut found_by: HashMap<i64, BTreeSet<String>> = HashMap::new();

    for f in findings.iter() {
        let entry = found_by.entry(f.id).or_default();
        for node in &f.found_by_nodes {
            entry.insert(node.clone());
        }
        if !f.node_key.is_empty() {
            entry.insert(f.node_key.clone());
        }
    }

    for cluster in &output.clusters {
        let canon = resolve(cluster.canonical_finding_id);
        let Some(&canon_idx) = by_id.get(&canon) else {
            continue;
        };
        if dup_of.contains_key(&canon) || findings[canon_idx].duplicate_of_id.is_some() {
            continue;
        }
        canonical_roots.insert(canon);
        let extra_nodes = normalize_string_list(&cluster.found_by_nodes);
        if let Some(set) = found_by.get_mut(&canon) {
            set.extend(extra_nodes);
        }
        for raw_dup in &cluster.duplicate_ids {
            let dup = resolve(*raw_dup);
            if dup == canon || canonical_roots.contains(&dup) || dup_of.contains_key(&dup) {
                continue;
            }
            let Some(&dup_idx) = by_id.get(&dup) else {
                continue;
            };
            if is_protected_finding(&findings[dup_idx]) {
                continue;
            }
            let dup_origin = findings[dup_idx].node_key.clone();
            if !dup_origin.is_empty()
                && let Some(set) = found_by.get_mut(&canon)
            {
                set.insert(dup_origin);
            }
            dup_of.insert(dup, canon);
        }
    }

    for (&dup_id, &canon_id) in &dup_of {
        if let Some(&idx) = by_id.get(&dup_id) {
            findings[idx].duplicate_of_id = Some(canon_id);
            findings[idx].updated_at = now;
        }
    }
    for (id, nodes) in found_by {
        if let Some(&idx) = by_id.get(&id) {
            findings[idx].found_by_nodes = nodes.into_iter().collect();
        }
    }

    for dismissal in &output.dismissals {
        let fid = resolve(dismissal.finding_id);
        let Some(&idx) = by_id.get(&fid) else {
            continue;
        };
        let f = &mut findings[idx];
        if canonical_roots.contains(&fid) || f.duplicate_of_id.is_some() || is_protected_finding(f)
        {
            continue;
        }
        f.triage_status = ReviewFindingTriageStatus::Dismissed;
        f.main_agent_note = sanitize_audit_error(&dismissal.reason);
        f.updated_at = now;
    }
    by_id.clear();
}

fn edge(from: ReviewStep, to: ReviewStep) -> ReviewAuditGraphEdge {
    ReviewAuditGraphEdge {
        from_node: from.node_key().to_string(),
        to_node: to.node_key().to_string(),
        label: String::new(),
        style: "solid".to_string(),
    }
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_string();
    }
    raw.chars().take(max_chars).collect()
}
