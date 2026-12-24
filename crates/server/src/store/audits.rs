//! Multi-agent audit graph, runs, findings, synthesis, and prompt history persistence.

use std::collections::{BTreeSet, HashMap, HashSet};

use krakozhia_api::skills::is_review_lockfile;
use krakozhia_api::types::{
    AuditContextResponse, AuditPlan, AuditPromptRecord, CompleteAuditRunRequest,
    FailAuditRunRequest, FileChangeType, FinalizeAuditRequest, InjectedContextItem, ReviewAudit,
    ReviewAuditDetailResponse, ReviewAuditGraphEdge, ReviewAuditMode, ReviewAuditNodeKind,
    ReviewAuditPromptPhase, ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus, ReviewFile,
    ReviewFinding, ReviewFindingHumanDecision, ReviewFindingReference, ReviewFindingTriageStatus,
    ReviewStatus, RevisionStatus, StartAuditRequest, SynthesizerOutput,
    UpdateAuditRunStatusRequest,
};
use sqlx::postgres::PgRow;
use sqlx::{Postgres, Row, Transaction};

use super::anchors::anchor_and_normalize_finding;
use super::reviews::load_review_files_tx;
use super::skills::SkillFilter;
use super::{
    Store, StoreError, audit_mode_str, audit_node_kind_str, audit_run_status_str, audit_status_str,
    finding_category_str, finding_likelihood_str, finding_severity_str, finding_side_str,
    generate_prefixed_id, infer_review_language, is_terminal_audit_status,
    normalize_code_references, normalize_language, normalize_node_key, parse_audit_mode,
    parse_audit_node_kind, parse_audit_run_status, parse_audit_status, parse_finding_category,
    parse_finding_likelihood, parse_finding_severity, parse_finding_side, parse_human_decision,
    parse_prompt_phase, parse_review_status, parse_revision_status, parse_triage_status,
    prompt_phase_str, resolve_node_key_and_reviewer, sanitize_audit_error, scan_labeled_secrets,
};

const NODE_KEY_CODEX_FULL: &str = "codex:full";
const NODE_KEY_AGY_GENERAL: &str = "agy:general";

/// Seed row inserted or updated in `review_audit_runs`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditRunSeed {
    /// Graph node key.
    pub node_key: String,
    /// Reviewer queue slug.
    pub reviewer: String,
    /// Graph node role.
    pub node_kind: ReviewAuditNodeKind,
    /// Display label.
    pub label: String,
    /// Initial or updated node status.
    pub status: ReviewAuditRunStatus,
    /// Assigned model identifier.
    pub model: String,
    /// Assigned reasoning effort.
    pub reasoning_effort: String,
    /// Planner focus instructions Markdown.
    pub focus_md: String,
    /// Assigned diff bundle IDs.
    pub target_bundles: Vec<String>,
    /// Assigned DB skill names.
    pub assigned_skills: Vec<String>,
    /// Reason when status is `skipped`.
    pub skip_reason: String,
}

/// Result returned by audit transition queries that may be idempotent retries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditTransitionResult {
    /// Loaded audit detail snapshot after the query.
    pub detail: ReviewAuditDetailResponse,
    /// True when the query changed audit or run state.
    pub changed: bool,
}

/// Result returned when creating a new review audit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateAuditResult {
    /// True when a new audit row was inserted.
    pub created: bool,
    /// Audit detail when `created` is true.
    pub detail: Option<ReviewAuditDetailResponse>,
    /// Prior reviewer sessions keyed by node key.
    pub prior_sessions: HashMap<String, String>,
}

/// Result returned when re-queuing a failed audit node for retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetAuditRunResult {
    /// Updated audit detail.
    pub detail: ReviewAuditDetailResponse,
    /// Audit status before reset.
    pub previous_audit_status: String,
    /// Run error message before reset.
    pub previous_run_error: String,
}

/// Actionable audit event emitted to an attaching implementing agent stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAuditWakeup {
    /// Event topic name (`agent_review.ready_for_triage` or `findings.fix_approved`).
    pub event: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Current audit lifecycle status.
    pub audit_status: String,
}

/// Result returned after recording one immutable audit prompt attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedPrompt {
    /// Database row identifier.
    pub id: i64,
    /// 1-based attempt number for this `(audit_id, node_key, phase)`.
    pub attempt: i32,
}

impl Store {
    /// Creates an audit row and initial node run rows for a ready revision.
    pub async fn create_audit(
        &self,
        review_id: &str,
        req: &StartAuditRequest,
        initial_runs: &[AuditRunSeed],
        graph_edges: &[ReviewAuditGraphEdge],
        only_if_first_for_revision: bool,
    ) -> Result<CreateAuditResult, StoreError> {
        let clean_review = review_id.trim();
        if clean_review.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id is required".to_string(),
            ));
        }
        if req.revision < 0 || req.base_revision < 0 {
            return Err(StoreError::InvalidArgument(
                "revision must be non-negative".to_string(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        let rev_row: Option<(String, i32)> =
            sqlx::query_as("SELECT status, current_revision FROM reviews WHERE id = $1 FOR UPDATE")
                .bind(clean_review)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((review_status_raw, current_rev)) = rev_row else {
            return Err(StoreError::NotFound(format!(
                "review \"{clean_review}\" not found"
            )));
        };
        if parse_review_status(&review_status_raw)? == ReviewStatus::Archived {
            return Err(StoreError::Conflict(
                "review is archived, reopen it before starting an audit".to_string(),
            ));
        }

        let target_rev = if req.revision == 0 {
            current_rev
        } else {
            req.revision
        };
        let rev_status_row: Option<(String,)> = sqlx::query_as(
            "SELECT status FROM review_revisions WHERE review_id = $1 AND revision = $2",
        )
        .bind(clean_review)
        .bind(target_rev)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((rev_status_raw,)) = rev_status_row else {
            return Err(StoreError::NotFound(format!(
                "revision {target_rev} not found on review \"{clean_review}\""
            )));
        };
        if parse_revision_status(&rev_status_raw)? != RevisionStatus::Ready {
            return Err(StoreError::Conflict(format!(
                "revision {target_rev} must be ready before auditing"
            )));
        }

        if only_if_first_for_revision {
            let (exists,): (bool,) = sqlx::query_as(
                "SELECT EXISTS (SELECT 1 FROM review_audits WHERE review_id = $1 AND revision = $2)",
            )
            .bind(clean_review)
            .bind(target_rev)
            .fetch_one(&mut *tx)
            .await?;
            if exists {
                return Ok(CreateAuditResult {
                    created: false,
                    detail: None,
                    prior_sessions: HashMap::new(),
                });
            }
        }

        let (mode, base_revision) = match req.mode {
            ReviewAuditMode::Delta if target_rev <= 1 => (ReviewAuditMode::Full, 0),
            ReviewAuditMode::Delta if req.base_revision == 0 || req.base_revision >= target_rev => {
                (ReviewAuditMode::Delta, target_rev - 1)
            }
            ReviewAuditMode::Delta => (ReviewAuditMode::Delta, req.base_revision),
            ReviewAuditMode::Full => (ReviewAuditMode::Full, 0),
        };

        let prior_sessions =
            load_prior_sessions_tx(&mut tx, clean_review, target_rev, true).await?;

        let audit_id = generate_prefixed_id("aud_");
        let workflow_id = format!("review-audit-{audit_id}");
        let edges_json = serde_json::to_value(graph_edges)?;

        sqlx::query(
            "INSERT INTO review_audits (
                id, review_id, revision, mode, base_revision, workflow_id, status, graph_edges_json
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(&audit_id)
        .bind(clean_review)
        .bind(target_rev)
        .bind(audit_mode_str(mode))
        .bind(base_revision)
        .bind(&workflow_id)
        .bind(audit_status_str(ReviewAuditStatus::Queued))
        .bind(edges_json)
        .execute(&mut *tx)
        .await?;

        let fallback_seeds;
        let seeds = if initial_runs.is_empty() {
            let reviewers = if req.reviewers.is_empty() {
                vec!["agy".to_string(), "codex".to_string()]
            } else {
                req.reviewers.clone()
            };
            fallback_seeds = reviewers
                .into_iter()
                .map(|reviewer| AuditRunSeed {
                    node_key: reviewer.clone(),
                    label: reviewer.clone(),
                    reviewer,
                    node_kind: ReviewAuditNodeKind::Reviewer,
                    status: ReviewAuditRunStatus::Queued,
                    ..Default::default()
                })
                .collect::<Vec<_>>();
            fallback_seeds.as_slice()
        } else {
            initial_runs
        };
        for seed in seeds {
            upsert_run_seed_tx(&mut tx, &audit_id, seed).await?;
        }

        let detail = load_audit_detail_tx(&mut tx, &audit_id).await?;
        tx.commit().await?;
        Ok(CreateAuditResult {
            created: true,
            detail: Some(detail),
            prior_sessions,
        })
    }

    /// Lists audits for a review ordered newest first.
    pub async fn list_audits(&self, review_id: &str) -> Result<Vec<ReviewAudit>, StoreError> {
        let clean_review = review_id.trim();
        if clean_review.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id is required".to_string(),
            ));
        }
        let (exists,): (bool,) =
            sqlx::query_as("SELECT EXISTS (SELECT 1 FROM reviews WHERE id = $1)")
                .bind(clean_review)
                .fetch_one(&self.pool)
                .await?;
        if !exists {
            return Err(StoreError::NotFound(format!(
                "review \"{clean_review}\" not found"
            )));
        }
        let rows = sqlx::query(
            "SELECT id, review_id, revision, mode, base_revision, workflow_id, workflow_run_id,
                    status, triage_summary_md, error_message, graph_edges_json, created_at, updated_at
             FROM review_audits
             WHERE review_id = $1
             ORDER BY created_at DESC, id DESC",
        )
        .bind(clean_review)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(decode_audit_row).collect()
    }

    /// Loads one audit detail with runs and findings.
    pub async fn get_audit_detail(
        &self,
        review_id: &str,
        audit_id: &str,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        if detail.audit.review_id != clean_review {
            return Err(StoreError::NotFound(format!(
                "audit \"{clean_audit}\" not found on review \"{clean_review}\""
            )));
        }
        Ok(detail)
    }

    /// Loads the newest audit for a review and optional revision filter.
    pub async fn get_latest_audit(
        &self,
        review_id: &str,
        revision: Option<i32>,
    ) -> Result<Option<ReviewAuditDetailResponse>, StoreError> {
        let clean_review = review_id.trim();
        if clean_review.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id is required".to_string(),
            ));
        }
        let rev_filter = revision.unwrap_or(0);
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT id FROM review_audits
             WHERE review_id = $1 AND ($2 <= 0 OR revision = $2)
             ORDER BY created_at DESC, id DESC
             LIMIT 1",
        )
        .bind(clean_review)
        .bind(rev_filter)
        .fetch_optional(&self.pool)
        .await?;
        let Some((audit_id,)) = row else {
            return Ok(None);
        };
        let mut tx = self.pool.begin().await?;
        let detail = load_audit_detail_tx(&mut tx, &audit_id).await?;
        tx.commit().await?;
        Ok(Some(detail))
    }

    /// Loads the full worker execution context for one audit.
    pub async fn get_audit_context(
        &self,
        audit_id: &str,
    ) -> Result<AuditContextResponse, StoreError> {
        let clean_audit = audit_id.trim();
        if clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "audit_id is required".to_string(),
            ));
        }
        let row = sqlx::query(
            "SELECT id, review_id, revision, mode, base_revision, workflow_id, workflow_run_id,
                    status, triage_summary_md, error_message, graph_edges_json, created_at, updated_at
             FROM review_audits
             WHERE id = $1",
        )
        .bind(clean_audit)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!(
                "audit \"{clean_audit}\" not found"
            )));
        };
        let audit = decode_audit_row(&row)?;

        let review_detail = self
            .get_review(&audit.review_id, Some(audit.revision), true)
            .await?;

        let base_detail = if audit.mode == ReviewAuditMode::Delta
            && audit.base_revision > 0
            && audit.base_revision != audit.revision
        {
            match self
                .get_review(&audit.review_id, Some(audit.base_revision), true)
                .await
            {
                Ok(detail) => Some(detail),
                Err(StoreError::NotFound(_)) => None,
                Err(err) => return Err(err),
            }
        } else {
            None
        };

        let prior_rev = if audit.base_revision > 0 {
            Some(audit.base_revision)
        } else {
            self.get_latest_audited_revision_before(&audit.review_id, audit.revision)
                .await?
        };
        let prior_audit = match prior_rev {
            Some(rev) => self.get_latest_audit(&audit.review_id, Some(rev)).await?,
            None => None,
        };

        let touched_paths = collect_review_file_paths(&review_detail.files);
        let languages = collect_review_languages(&review_detail.files);
        let skill_filter = SkillFilter {
            project: Some(review_detail.review.project.clone()),
            include_general: true,
            include_language_agnostic: !touched_paths.is_empty() && !languages.is_empty(),
            language_agnostic_only: touched_paths.is_empty() || languages.is_empty(),
            languages,
            file_paths: touched_paths,
            lens: None,
            include_disabled: false,
        };
        let review_skills = self.list_skills(&skill_filter).await?;

        Ok(AuditContextResponse {
            review_detail,
            base_detail,
            prior_audit,
            review_skills,
        })
    }

    /// Marks one non-terminal audit and its active runs cancelled.
    pub async fn cancel_audit_in_db(
        &self,
        review_id: &str,
        audit_id: &str,
        reason: &str,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        let status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if !is_terminal_audit_status(status) {
            sqlx::query(
                "UPDATE review_audits
                 SET status = $2,
                     error_message = CASE WHEN $3 <> '' THEN $3 ELSE error_message END,
                     updated_at = NOW()
                 WHERE id = $1",
            )
            .bind(clean_audit)
            .bind(audit_status_str(ReviewAuditStatus::Cancelled))
            .bind(sanitize_audit_error(reason))
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE review_audit_runs
                 SET status = $2,
                     stage_message = 'Cancelled',
                     finished_at = COALESCE(finished_at, NOW()),
                     updated_at = NOW()
                 WHERE audit_id = $1 AND status IN ('queued', 'running')",
            )
            .bind(clean_audit)
            .bind(audit_run_status_str(ReviewAuditRunStatus::Cancelled))
            .execute(&mut *tx)
            .await?;
        }

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Lists non-terminal audits for a review, optionally restricted to revisions before `before_revision`.
    pub async fn list_active_audits_for_review(
        &self,
        review_id: &str,
        before_revision: Option<i32>,
    ) -> Result<Vec<ReviewAudit>, StoreError> {
        let clean_review = review_id.trim();
        if clean_review.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id is required".to_string(),
            ));
        }
        let before = before_revision.unwrap_or(0);
        let rows = sqlx::query(
            "SELECT id, review_id, revision, mode, base_revision, workflow_id, workflow_run_id,
                    status, triage_summary_md, error_message, graph_edges_json, created_at, updated_at
             FROM review_audits
             WHERE review_id = $1
               AND ($2 <= 0 OR revision < $2)
               AND status NOT IN ('completed', 'failed', 'cancelled')
             ORDER BY created_at DESC, id DESC",
        )
        .bind(clean_review)
        .bind(before)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(decode_audit_row).collect()
    }

    /// Records Stage 0 gate node state and initial graph edges.
    pub async fn upsert_audit_gate(
        &self,
        review_id: &str,
        audit_id: &str,
        runs: &[AuditRunSeed],
        edges: &[ReviewAuditGraphEdge],
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        self.upsert_audit_graph_state(review_id, audit_id, runs, Some(edges), None)
            .await
    }

    /// Records validated planner state, specialist node rows, and graph edges.
    pub async fn apply_audit_plan(
        &self,
        review_id: &str,
        audit_id: &str,
        runs: &[AuditRunSeed],
        edges: &[ReviewAuditGraphEdge],
        plan: Option<&AuditPlan>,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let plan_json = match plan {
            Some(p) => Some(serde_json::to_value(p)?),
            None => None,
        };
        self.upsert_audit_graph_state(review_id, audit_id, runs, Some(edges), plan_json)
            .await
    }

    async fn upsert_audit_graph_state(
        &self,
        review_id: &str,
        audit_id: &str,
        runs: &[AuditRunSeed],
        edges: Option<&[ReviewAuditGraphEdge]>,
        plan_json: Option<serde_json::Value>,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        let status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if status == ReviewAuditStatus::Cancelled {
            let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
            tx.commit().await?;
            return Ok(detail);
        }

        let edges_json = match edges {
            Some(slice) => Some(serde_json::to_value(slice)?),
            None => None,
        };
        sqlx::query(
            "UPDATE review_audits
             SET graph_edges_json = COALESCE($2, graph_edges_json),
                 plan_json = COALESCE($3, plan_json),
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(clean_audit)
        .bind(edges_json)
        .bind(plan_json)
        .execute(&mut *tx)
        .await?;

        for seed in runs {
            upsert_run_seed_tx(&mut tx, clean_audit, seed).await?;
        }

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Updates progress metadata for one audit graph node run.
    pub async fn update_audit_run_status(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
        req: &UpdateAuditRunStatusRequest,
    ) -> Result<ReviewAuditRun, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }
        let clean_node = normalize_node_key(node_key)?;

        let mut tx = self.pool.begin().await?;
        let audit_status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if audit_status == ReviewAuditStatus::Cancelled {
            return Err(StoreError::Conflict(format!(
                "audit {clean_audit} is cancelled"
            )));
        }

        let current_run_row: Option<(String,)> = sqlx::query_as(
            "SELECT status FROM review_audit_runs WHERE audit_id = $1 AND node_key = $2 FOR UPDATE",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((current_status_raw,)) = current_run_row else {
            return Err(StoreError::NotFound(format!(
                "run \"{clean_node}\" not found on audit \"{clean_audit}\""
            )));
        };
        let current_status = parse_audit_run_status(&current_status_raw)?;
        if let Some(next_status) = req.status
            && matches!(
                current_status,
                ReviewAuditRunStatus::Completed
                    | ReviewAuditRunStatus::Failed
                    | ReviewAuditRunStatus::Cancelled
                    | ReviewAuditRunStatus::Skipped
            )
            && next_status != current_status
        {
            return Err(StoreError::Conflict(format!(
                "run \"{clean_node}\" is already {current_status_raw}"
            )));
        }

        let status_str = req.status.map(audit_run_status_str).unwrap_or("");
        let stage = sanitize_audit_error(&req.stage_message);
        let err_msg = sanitize_audit_error(&req.error_message);
        let session_id = req.session_id.trim();
        let prompt_md = req.prompt_md.trim();
        let injected_json = if req.injected_context.is_empty() {
            None
        } else {
            Some(serde_json::to_value(&req.injected_context)?)
        };

        let row = sqlx::query(
            "UPDATE review_audit_runs
             SET status = CASE WHEN $3 <> '' THEN $3 ELSE status END,
                 stage_message = CASE WHEN $4 <> '' THEN $4 ELSE stage_message END,
                 session_id = CASE WHEN $5 <> '' THEN $5 ELSE session_id END,
                 error_message = CASE WHEN $6 <> '' THEN $6 ELSE error_message END,
                 prompt_md = CASE WHEN $7 <> '' THEN $7 ELSE prompt_md END,
                 injected_context_json = COALESCE($8, injected_context_json),
                 started_at = CASE WHEN $3 = 'running' AND started_at IS NULL THEN NOW() ELSE started_at END,
                 finished_at = CASE WHEN $3 IN ('completed', 'failed', 'cancelled', 'skipped') THEN NOW() ELSE finished_at END,
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2
             RETURNING id, audit_id, reviewer, node_key, node_kind, label, status, stage_message,
                       session_id, summary_md, error_message, model, reasoning_effort, focus_md,
                       target_bundles, assigned_skills, raw_finding_count, skip_reason,
                       (prompt_md <> '') AS has_prompt, started_at, finished_at, updated_at",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .bind(status_str)
        .bind(stage)
        .bind(session_id)
        .bind(err_msg)
        .bind(prompt_md)
        .bind(injected_json.clone())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!(
                "run \"{clean_node}\" not found on audit \"{clean_audit}\""
            )));
        };
        let run = decode_audit_run_row(&row)?;

        if !prompt_md.is_empty() || injected_json.is_some() {
            let history_json = injected_json.unwrap_or_else(|| serde_json::json!([]));
            sqlx::query(
                "INSERT INTO review_audit_prompt_history (
                    audit_id, node_key, attempt, phase, prompt_md, injected_context_json
                )
                SELECT $1, $2, COALESCE(MAX(attempt), 0) + 1, $3, $4, $5
                FROM review_audit_prompt_history
                WHERE audit_id = $1 AND node_key = $2 AND phase = $3",
            )
            .bind(clean_audit)
            .bind(&clean_node)
            .bind(prompt_phase_str(ReviewAuditPromptPhase::Pass1))
            .bind(prompt_md)
            .bind(history_json)
            .execute(&mut *tx)
            .await?;
        }

        if req.status == Some(ReviewAuditRunStatus::Running)
            && audit_status == ReviewAuditStatus::Queued
        {
            sqlx::query("UPDATE review_audits SET status = $2, updated_at = NOW() WHERE id = $1")
                .bind(clean_audit)
                .bind(audit_status_str(ReviewAuditStatus::Reviewing))
                .execute(&mut *tx)
                .await?;
        }

        tx.commit().await?;
        Ok(run)
    }

    /// Replaces findings for one node run and marks that run completed.
    pub async fn complete_audit_run(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
        req: &CompleteAuditRunRequest,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }
        let resolved = resolve_node_key_and_reviewer(node_key, "")?;
        let summary_md = req.summary_md.trim();
        scan_labeled_secrets("summary_md", summary_md)?;

        let mut tx = self.pool.begin().await?;
        let header: Option<(String, i32)> = sqlx::query_as(
            "SELECT status, revision FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE",
        )
        .bind(clean_audit)
        .bind(clean_review)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((status_raw, revision)) = header else {
            return Err(StoreError::NotFound(format!(
                "audit \"{clean_audit}\" not found on review \"{clean_review}\""
            )));
        };
        let audit_status = parse_audit_status(&status_raw)?;
        if matches!(
            audit_status,
            ReviewAuditStatus::Cancelled
                | ReviewAuditStatus::Completed
                | ReviewAuditStatus::Failed
                | ReviewAuditStatus::FixesApproved
        ) {
            return Err(StoreError::Conflict(format!(
                "audit {clean_audit} is {status_raw}"
            )));
        }

        let files = load_review_files_tx(&mut tx, clean_review, revision).await?;
        sqlx::query("DELETE FROM review_findings WHERE audit_id = $1 AND node_key = $2")
            .bind(clean_audit)
            .bind(&resolved.node_key)
            .execute(&mut *tx)
            .await?;

        let mut raw_count: i32 = 0;
        let found_by = vec![resolved.node_key.clone()];
        for raw in &req.findings {
            let title = raw.title.trim();
            let body = raw.body_md.trim();
            if title.is_empty() || body.is_empty() {
                continue;
            }
            let trigger = raw.trigger_md.trim();
            let fix = raw.suggested_fix_md.trim();
            scan_labeled_secrets("title", title)?;
            scan_labeled_secrets("body_md", body)?;
            scan_labeled_secrets("trigger_md", trigger)?;
            scan_labeled_secrets("suggested_fix_md", fix)?;

            let refs = normalize_code_references(&raw.references)?;
            let refs_json = serde_json::to_value(&refs)?;
            let anchor = anchor_and_normalize_finding(raw, &files);

            sqlx::query(
                "INSERT INTO review_findings (
                    audit_id, review_id, revision, reviewer, node_key, severity, likelihood, category,
                    file_path, side, start_line, end_line, code_snippet,
                    title, body_md, trigger_md, suggested_fix_md, references_json,
                    found_by_nodes, anchor_verified
                ) VALUES (
                    $1, $2, $3, $4, $5, $6, $7, $8,
                    $9, $10, $11, $12, $13,
                    $14, $15, $16, $17, $18,
                    $19, $20
                )",
            )
            .bind(clean_audit)
            .bind(clean_review)
            .bind(revision)
            .bind(&resolved.reviewer)
            .bind(&resolved.node_key)
            .bind(finding_severity_str(raw.severity))
            .bind(finding_likelihood_str(raw.likelihood))
            .bind(finding_category_str(raw.category))
            .bind(&anchor.file_path)
            .bind(finding_side_str(anchor.side))
            .bind(anchor.start_line)
            .bind(anchor.end_line)
            .bind(&anchor.code_snippet)
            .bind(title)
            .bind(body)
            .bind(trigger)
            .bind(fix)
            .bind(refs_json)
            .bind(&found_by)
            .bind(anchor.anchor_verified)
            .execute(&mut *tx)
            .await?;
            raw_count += 1;
        }

        let res = sqlx::query(
            "UPDATE review_audit_runs
             SET status = $3,
                 stage_message = 'Completed',
                 session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
                 summary_md = $5,
                 raw_finding_count = $6,
                 error_message = '',
                 started_at = COALESCE(started_at, NOW()),
                 finished_at = NOW(),
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2",
        )
        .bind(clean_audit)
        .bind(&resolved.node_key)
        .bind(audit_run_status_str(ReviewAuditRunStatus::Completed))
        .bind(req.session_id.trim())
        .bind(summary_md)
        .bind(raw_count)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!(
                "run \"{}\" not found on audit \"{clean_audit}\"",
                resolved.node_key
            )));
        }

        sqlx::query("UPDATE review_audits SET updated_at = NOW() WHERE id = $1")
            .bind(clean_audit)
            .execute(&mut *tx)
            .await?;

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Marks one audit graph node run failed.
    pub async fn fail_audit_run(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
        req: &FailAuditRunRequest,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }
        let clean_node = normalize_node_key(node_key)?;

        let mut tx = self.pool.begin().await?;
        let status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if matches!(
            status,
            ReviewAuditStatus::Cancelled | ReviewAuditStatus::Completed
        ) {
            let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
            tx.commit().await?;
            return Ok(detail);
        }

        let sanitized = sanitize_audit_error(&req.error_message);
        let err_msg = if sanitized.is_empty() {
            "reviewer run failed".to_string()
        } else {
            sanitized
        };
        let res = sqlx::query(
            "UPDATE review_audit_runs
             SET status = $3,
                 stage_message = 'Failed',
                 session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
                 error_message = $5,
                 started_at = COALESCE(started_at, NOW()),
                 finished_at = NOW(),
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .bind(audit_run_status_str(ReviewAuditRunStatus::Failed))
        .bind(req.session_id.trim())
        .bind(err_msg)
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!(
                "run \"{clean_node}\" not found on audit \"{clean_audit}\""
            )));
        }

        sqlx::query("UPDATE review_audits SET updated_at = NOW() WHERE id = $1")
            .bind(clean_audit)
            .execute(&mut *tx)
            .await?;

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Persists deterministic anchor verification verdicts for existing findings in one audit.
    /// Returns the locked audit status when updates are applied, or `None` when skipped or cancelled.
    pub async fn set_finding_anchor_verifications(
        &self,
        review_id: &str,
        audit_id: &str,
        verdicts: &[(i64, bool)],
    ) -> Result<Option<ReviewAuditStatus>, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }
        if verdicts.is_empty() {
            return Ok(None);
        }

        let mut tx = self.pool.begin().await?;
        let status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if status == ReviewAuditStatus::Cancelled {
            tx.commit().await?;
            return Ok(None);
        }
        let mut changed = false;
        for &(finding_id, verified) in verdicts {
            let res = sqlx::query(
                "UPDATE review_findings
                 SET anchor_verified = $4, updated_at = NOW()
                 WHERE id = $1 AND audit_id = $2 AND review_id = $3
                   AND anchor_verified IS DISTINCT FROM $4",
            )
            .bind(finding_id)
            .bind(clean_audit)
            .bind(clean_review)
            .bind(verified)
            .execute(&mut *tx)
            .await?;
            changed |= res.rows_affected() > 0;
        }
        tx.commit().await?;
        Ok(changed.then_some(status))
    }

    /// Re-queues one failed node run for retry.
    pub async fn reset_audit_run_for_retry(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
    ) -> Result<ResetAuditRunResult, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }
        let clean_node = normalize_node_key(node_key)?;
        if matches!(clean_node.as_str(), "gate" | "planner") {
            return Err(StoreError::InvalidArgument(format!(
                "node \"{clean_node}\" cannot be retried"
            )));
        }

        let mut tx = self.pool.begin().await?;
        let audit_status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if !matches!(
            audit_status,
            ReviewAuditStatus::AwaitingTriage
                | ReviewAuditStatus::AwaitingHuman
                | ReviewAuditStatus::Failed
        ) {
            return Err(StoreError::Conflict(format!(
                "cannot retry a node while audit is {}",
                audit_status_str(audit_status)
            )));
        }

        let run_row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT status, error_message, node_kind
             FROM review_audit_runs
             WHERE audit_id = $1 AND node_key = $2
             FOR UPDATE",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((run_status_raw, run_error, node_kind_raw)) = run_row else {
            return Err(StoreError::NotFound(format!(
                "run \"{clean_node}\" not found on audit \"{clean_audit}\""
            )));
        };
        if matches!(
            parse_audit_node_kind(&node_kind_raw)?,
            ReviewAuditNodeKind::Gate | ReviewAuditNodeKind::Planner
        ) {
            return Err(StoreError::InvalidArgument(format!(
                "node \"{clean_node}\" cannot be retried"
            )));
        }
        if parse_audit_run_status(&run_status_raw)? != ReviewAuditRunStatus::Failed {
            return Err(StoreError::Conflict(format!(
                "node \"{clean_node}\" is {run_status_raw}, only failed runs can be retried"
            )));
        }

        sqlx::query(
            "UPDATE review_audit_runs
             SET status = $3,
                 stage_message = 'Retrying',
                 error_message = '',
                 finished_at = NULL,
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .bind(audit_run_status_str(ReviewAuditRunStatus::Queued))
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE review_audits SET status = $2, error_message = '', updated_at = NOW() WHERE id = $1",
        )
        .bind(clean_audit)
        .bind(audit_status_str(ReviewAuditStatus::Reviewing))
        .execute(&mut *tx)
        .await?;

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(ResetAuditRunResult {
            detail,
            previous_audit_status: audit_status_str(audit_status).to_string(),
            previous_run_error: run_error,
        })
    }

    /// Validates and persists Stage 2 duplicate clusters, node agreement, and auto-dismissals.
    pub async fn apply_audit_synthesis(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
        output: &SynthesizerOutput,
    ) -> Result<AuditTransitionResult, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }
        let target_key = if node_key.trim().is_empty() {
            "synthesizer"
        } else {
            node_key
        };
        let clean_node = normalize_node_key(target_key)?;

        let mut tx = self.pool.begin().await?;
        let audit_status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if audit_status == ReviewAuditStatus::Cancelled {
            let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
            tx.commit().await?;
            return Ok(AuditTransitionResult {
                detail,
                changed: false,
            });
        }

        if !output.failed_message.trim().is_empty() {
            let res = sqlx::query(
                "UPDATE review_audit_runs
                 SET status = $3,
                     stage_message = 'Failed',
                     session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
                     summary_md = CASE WHEN $5 <> '' THEN $5 ELSE summary_md END,
                     error_message = $6,
                     started_at = COALESCE(started_at, NOW()),
                     finished_at = NOW(),
                     updated_at = NOW()
                 WHERE audit_id = $1 AND node_key = $2
                   AND (status <> $3 OR error_message <> $6)",
            )
            .bind(clean_audit)
            .bind(&clean_node)
            .bind(audit_run_status_str(ReviewAuditRunStatus::Failed))
            .bind(output.session_id.trim())
            .bind(output.summary_md.trim())
            .bind(sanitize_audit_error(&output.failed_message))
            .execute(&mut *tx)
            .await?;
            let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
            tx.commit().await?;
            return Ok(AuditTransitionResult {
                detail,
                changed: res.rows_affected() > 0,
            });
        }

        let findings = list_findings_tx(&mut tx, clean_audit).await?;
        let mut finding_node = HashMap::with_capacity(findings.len());
        let mut finding_protected = HashSet::new();
        let mut kept_duplicate = HashSet::new();
        let mut finding_decision = HashMap::with_capacity(findings.len());
        let mut sorted_ids = Vec::with_capacity(findings.len());
        for f in &findings {
            sorted_ids.push(f.id);
            let origin = if f.node_key.is_empty() {
                f.reviewer.clone()
            } else {
                f.node_key.clone()
            };
            finding_node.insert(f.id, origin);
            finding_decision.insert(f.id, f.human_decision);
            if f.human_decision != ReviewFindingHumanDecision::Pending
                || f.triage_status == ReviewFindingTriageStatus::Confirmed
            {
                finding_protected.insert(f.id);
                if f.duplicate_of_id.is_some() {
                    kept_duplicate.insert(f.id);
                }
            }
        }
        sorted_ids.sort_unstable();

        for cluster in &output.clusters {
            if !finding_node.contains_key(&cluster.canonical_finding_id) {
                return Err(StoreError::InvalidArgument(format!(
                    "canonical finding {} does not belong to audit {clean_audit}",
                    cluster.canonical_finding_id
                )));
            }
            for dup_id in &cluster.duplicate_ids {
                if !finding_node.contains_key(dup_id) {
                    return Err(StoreError::InvalidArgument(format!(
                        "duplicate finding {dup_id} does not belong to audit {clean_audit}"
                    )));
                }
            }
        }
        for dismissal in &output.dismissals {
            if !finding_node.contains_key(&dismissal.finding_id) {
                return Err(StoreError::InvalidArgument(format!(
                    "dismissed finding {} does not belong to audit {clean_audit}",
                    dismissal.finding_id
                )));
            }
        }

        let mut raw_dup_of: HashMap<i64, i64> = HashMap::new();
        let mut cluster_canonicals = HashSet::new();
        for cluster in &output.clusters {
            if kept_duplicate.contains(&cluster.canonical_finding_id) {
                continue;
            }
            cluster_canonicals.insert(cluster.canonical_finding_id);
            for &dup_id in &cluster.duplicate_ids {
                if dup_id == cluster.canonical_finding_id || finding_protected.contains(&dup_id) {
                    continue;
                }
                raw_dup_of
                    .entry(dup_id)
                    .or_insert(cluster.canonical_finding_id);
            }
        }

        let dup_of = flatten_duplicate_edges(&sorted_ids, &raw_dup_of, &finding_protected);

        let mut found_by: HashMap<i64, BTreeSet<String>> = HashMap::with_capacity(sorted_ids.len());
        for &id in &sorted_ids {
            let set = found_by.entry(id).or_default();
            if let Some(nk) = finding_node.get(&id).filter(|s| !s.is_empty()) {
                set.insert(nk.clone());
            }
        }
        let mut canon_roots: HashSet<i64> = cluster_canonicals
            .into_iter()
            .filter(|id| !dup_of.contains_key(id))
            .collect();
        for &dup_id in &sorted_ids {
            if let Some(&canon_id) = dup_of.get(&dup_id) {
                canon_roots.insert(canon_id);
                if let Some(dup_node) = finding_node.get(&dup_id).filter(|s| !s.is_empty()) {
                    found_by
                        .entry(canon_id)
                        .or_default()
                        .insert(dup_node.clone());
                }
            }
        }

        let mut changed = false;
        for &id in &sorted_ids {
            let nodes: Vec<String> = found_by
                .get(&id)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            let res = if finding_protected.contains(&id) {
                sqlx::query(
                    "UPDATE review_findings
                     SET found_by_nodes = $3, updated_at = NOW()
                     WHERE id = $1 AND audit_id = $2
                       AND found_by_nodes IS DISTINCT FROM $3",
                )
                .bind(id)
                .bind(clean_audit)
                .bind(nodes)
                .execute(&mut *tx)
                .await?
            } else {
                let target_dup = dup_of.get(&id).copied();
                sqlx::query(
                    "UPDATE review_findings
                     SET found_by_nodes = $3, duplicate_of_id = $4, updated_at = NOW()
                     WHERE id = $1 AND audit_id = $2
                       AND (found_by_nodes IS DISTINCT FROM $3 OR duplicate_of_id IS DISTINCT FROM $4)",
                )
                .bind(id)
                .bind(clean_audit)
                .bind(nodes)
                .bind(target_dup)
                .execute(&mut *tx)
                .await?
            };
            changed |= res.rows_affected() > 0;
        }

        for dismissal in &output.dismissals {
            if canon_roots.contains(&dismissal.finding_id) {
                continue;
            }
            if finding_decision.get(&dismissal.finding_id)
                != Some(&ReviewFindingHumanDecision::Pending)
            {
                continue;
            }
            let sanitized = sanitize_audit_error(&dismissal.reason);
            let reason = if sanitized.is_empty() {
                "auto-dismissed during synthesis".to_string()
            } else {
                sanitized
            };
            let res = sqlx::query(
                "UPDATE review_findings
                 SET triage_status = CASE WHEN triage_status = 'pending' THEN 'dismissed' ELSE triage_status END,
                     main_agent_note = CASE WHEN main_agent_note = '' THEN $3 ELSE main_agent_note END,
                     updated_at = NOW()
                 WHERE id = $1 AND audit_id = $2
                   AND (triage_status = 'pending' OR main_agent_note = '')",
            )
            .bind(dismissal.finding_id)
            .bind(clean_audit)
            .bind(reason)
            .execute(&mut *tx)
            .await?;
            changed |= res.rows_affected() > 0;
        }

        let run_res = sqlx::query(
            "UPDATE review_audit_runs
             SET status = $3,
                 stage_message = 'Completed',
                 session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
                 summary_md = CASE WHEN $5 <> '' THEN $5 ELSE summary_md END,
                 error_message = '',
                 started_at = COALESCE(started_at, NOW()),
                 finished_at = NOW(),
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2
               AND (
                   status <> $3
                   OR ($4 <> '' AND session_id <> $4)
                   OR ($5 <> '' AND summary_md <> $5)
                   OR error_message <> ''
               )",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .bind(audit_run_status_str(ReviewAuditRunStatus::Completed))
        .bind(output.session_id.trim())
        .bind(output.summary_md.trim())
        .execute(&mut *tx)
        .await?;
        changed |= run_res.rows_affected() > 0;

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(AuditTransitionResult { detail, changed })
    }

    /// Marks the synthesizer node skipped with a reason.
    pub async fn skip_audit_synthesizer(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
        skip_reason: &str,
    ) -> Result<AuditTransitionResult, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }
        let clean_node = normalize_node_key(node_key)?;
        let clean_reason = sanitize_audit_error(skip_reason);

        let mut tx = self.pool.begin().await?;
        let audit_status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if audit_status == ReviewAuditStatus::Cancelled {
            let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
            tx.commit().await?;
            return Ok(AuditTransitionResult {
                detail,
                changed: false,
            });
        }
        let res = sqlx::query(
            "UPDATE review_audit_runs
             SET status = $3,
                 stage_message = 'Skipped',
                 skip_reason = $4,
                 error_message = '',
                 finished_at = NOW(),
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2
               AND (
                   status <> $3
                   OR skip_reason <> $4
                   OR error_message <> ''
               )",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .bind(audit_run_status_str(ReviewAuditRunStatus::Skipped))
        .bind(&clean_reason)
        .execute(&mut *tx)
        .await?;

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        if res.rows_affected() == 0 && !detail.runs.iter().any(|r| r.node_key == clean_node) {
            return Err(StoreError::NotFound(format!(
                "run \"{clean_node}\" not found on audit \"{clean_audit}\""
            )));
        }

        tx.commit().await?;
        Ok(AuditTransitionResult {
            detail,
            changed: res.rows_affected() > 0,
        })
    }

    /// Reconciles failed reviewers and transitions audit status after Pass 1 completes.
    pub async fn finalize_audit(
        &self,
        review_id: &str,
        audit_id: &str,
        req: &FinalizeAuditRequest,
    ) -> Result<AuditTransitionResult, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        let audit_status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if matches!(
            audit_status,
            ReviewAuditStatus::Cancelled | ReviewAuditStatus::Completed
        ) {
            let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
            tx.commit().await?;
            return Ok(AuditTransitionResult {
                detail,
                changed: false,
            });
        }

        let mut failed_updated = false;
        for failed in &req.failed_reviewers {
            let Ok(resolved) = resolve_node_key_and_reviewer(&failed.node_key, &failed.reviewer)
            else {
                continue;
            };
            let sanitized = sanitize_audit_error(&failed.error);
            let err_msg = if sanitized.is_empty() {
                "reviewer activity failed".to_string()
            } else {
                sanitized
            };
            let res = sqlx::query(
                "UPDATE review_audit_runs
                 SET status = $3,
                     stage_message = 'Failed',
                     error_message = CASE WHEN error_message <> '' THEN error_message ELSE $4 END,
                     finished_at = COALESCE(finished_at, NOW()),
                     updated_at = NOW()
                 WHERE audit_id = $1 AND node_key = $2 AND status IN ('queued', 'running')",
            )
            .bind(clean_audit)
            .bind(&resolved.node_key)
            .bind(audit_run_status_str(ReviewAuditRunStatus::Failed))
            .bind(err_msg)
            .execute(&mut *tx)
            .await?;
            if res.rows_affected() > 0 {
                failed_updated = true;
            }
        }

        let runs = list_audit_runs_tx(&mut tx, clean_audit).await?;
        let mut completed_count = 0usize;
        let mut failed_count = 0usize;
        let mut active_count = 0usize;
        for run in &runs {
            if !matches!(
                run.node_kind,
                ReviewAuditNodeKind::Reviewer | ReviewAuditNodeKind::Specialist
            ) {
                continue;
            }
            match run.status {
                ReviewAuditRunStatus::Completed => completed_count += 1,
                ReviewAuditRunStatus::Failed => failed_count += 1,
                ReviewAuditRunStatus::Queued | ReviewAuditRunStatus::Running => active_count += 1,
                ReviewAuditRunStatus::Cancelled | ReviewAuditRunStatus::Skipped => {}
            }
        }

        let (finding_count,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM review_findings WHERE audit_id = $1")
                .bind(clean_audit)
                .fetch_one(&mut *tx)
                .await?;

        let (next_status, err_msg, triage_summary) = if active_count > 0 {
            (ReviewAuditStatus::Reviewing, "", "")
        } else if completed_count == 0 {
            (ReviewAuditStatus::Failed, "all reviewers failed", "")
        } else if finding_count == 0 && failed_count == 0 {
            (
                ReviewAuditStatus::Completed,
                "",
                "All reviewers completed with zero findings.",
            )
        } else if finding_count == 0 && failed_count > 0 {
            (
                ReviewAuditStatus::AwaitingHuman,
                "",
                "Completed reviewer reported zero findings; another reviewer failed and can be retried.",
            )
        } else {
            (ReviewAuditStatus::AwaitingTriage, "", "")
        };

        let audit_res = sqlx::query(
            "UPDATE review_audits
             SET status = $2,
                 error_message = CASE WHEN $3 <> '' THEN $3 ELSE error_message END,
                 triage_summary_md = CASE WHEN $4 <> '' AND triage_summary_md = '' THEN $4 ELSE triage_summary_md END,
                 updated_at = NOW()
             WHERE id = $1
               AND (
                   status <> $2
                   OR ($3 <> '' AND error_message <> $3)
                   OR ($4 <> '' AND triage_summary_md = '')
               )",
        )
        .bind(clean_audit)
        .bind(audit_status_str(next_status))
        .bind(err_msg)
        .bind(triage_summary)
        .execute(&mut *tx)
        .await?;

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(AuditTransitionResult {
            detail,
            changed: failed_updated || audit_res.rows_affected() > 0,
        })
    }

    /// Records one immutable prompt snapshot in `review_audit_prompt_history`.
    pub async fn record_audit_prompt(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
        phase: ReviewAuditPromptPhase,
        prompt_md: &str,
        injected_context: &[InjectedContextItem],
    ) -> Result<RecordedPrompt, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        let clean_node = normalize_node_key(node_key)?;
        let clean_prompt = prompt_md.trim();
        if clean_review.is_empty() || clean_audit.is_empty() || clean_prompt.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id, audit_id, node_key, and prompt_md are required".to_string(),
            ));
        }

        let injected_json = serde_json::to_value(injected_context)?;
        let mut tx = self.pool.begin().await?;
        let _ = lock_audit_status(&mut tx, clean_review, clean_audit).await?;

        let (id, attempt): (i64, i32) = sqlx::query_as(
            "INSERT INTO review_audit_prompt_history (
                audit_id, node_key, attempt, phase, prompt_md, injected_context_json
            )
            SELECT $1, $2, COALESCE(MAX(attempt), 0) + 1, $3, $4, $5
            FROM review_audit_prompt_history
            WHERE audit_id = $1 AND node_key = $2 AND phase = $3
            RETURNING id, attempt",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .bind(prompt_phase_str(phase))
        .bind(clean_prompt)
        .bind(injected_json.clone())
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE review_audit_runs
             SET prompt_md = $3,
                 injected_context_json = $4,
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .bind(clean_prompt)
        .bind(injected_json)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(RecordedPrompt { id, attempt })
    }

    /// Lists all immutable prompt records for an audit ordered by creation.
    pub async fn get_audit_prompts(
        &self,
        review_id: &str,
        audit_id: &str,
    ) -> Result<Vec<AuditPromptRecord>, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }
        let (exists,): (bool,) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM review_audits WHERE id = $1 AND review_id = $2)",
        )
        .bind(clean_audit)
        .bind(clean_review)
        .fetch_one(&self.pool)
        .await?;
        if !exists {
            return Err(StoreError::NotFound(format!(
                "audit \"{clean_audit}\" not found on review \"{clean_review}\""
            )));
        }
        let rows = sqlx::query(
            "SELECT id, audit_id, node_key, attempt, phase, prompt_md, injected_context_json, created_at
             FROM review_audit_prompt_history
             WHERE audit_id = $1
             ORDER BY id ASC",
        )
        .bind(clean_audit)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let phase_raw: String = row.try_get("phase")?;
            let injected_val: serde_json::Value = row.try_get("injected_context_json")?;
            let injected_context: Vec<InjectedContextItem> = serde_json::from_value(injected_val)?;
            out.push(AuditPromptRecord {
                id: row.try_get("id")?,
                audit_id: row.try_get("audit_id")?,
                node_key: row.try_get("node_key")?,
                attempt: row.try_get("attempt")?,
                phase: parse_prompt_phase(&phase_raw)?,
                prompt_md: row.try_get("prompt_md")?,
                injected_context,
                created_at: row.try_get("created_at")?,
            });
        }
        Ok(out)
    }

    /// Returns latest prior CLI sessions before `before_revision`, mapped to `codex:full` and `agy:general`.
    pub async fn latest_prior_sessions(
        &self,
        review_id: &str,
        before_revision: i32,
    ) -> Result<HashMap<String, String>, StoreError> {
        let clean_review = review_id.trim();
        if clean_review.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id is required".to_string(),
            ));
        }
        let mut tx = self.pool.begin().await?;
        let sessions =
            load_prior_sessions_tx(&mut tx, clean_review, before_revision, false).await?;
        tx.commit().await?;
        Ok(sessions)
    }

    /// Resolves the owning `review_id` for `audit_id`.
    pub async fn get_audit_review_id(&self, audit_id: &str) -> Result<String, StoreError> {
        let clean_audit = audit_id.trim();
        if clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "audit_id is required".to_string(),
            ));
        }
        let row: Option<(String,)> =
            sqlx::query_as("SELECT review_id FROM review_audits WHERE id = $1")
                .bind(clean_audit)
                .fetch_optional(&self.pool)
                .await?;
        row.map(|(review_id,)| review_id)
            .ok_or_else(|| StoreError::NotFound(format!("audit \"{clean_audit}\" not found")))
    }

    /// Records the Temporal workflow ID and run ID for an audit.
    pub async fn set_audit_workflow_run(
        &self,
        audit_id: &str,
        workflow_id: &str,
        run_id: &str,
    ) -> Result<(), StoreError> {
        let clean_id = audit_id.trim();
        if clean_id.is_empty() {
            return Err(StoreError::InvalidArgument(
                "audit_id is required".to_string(),
            ));
        }
        let res = sqlx::query(
            "UPDATE review_audits
             SET workflow_id = CASE WHEN $2 <> '' THEN $2 ELSE workflow_id END,
                 workflow_run_id = $3,
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(clean_id)
        .bind(workflow_id.trim())
        .bind(run_id.trim())
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!(
                "audit \"{clean_id}\" not found"
            )));
        }
        Ok(())
    }

    /// Restores a queued node run back to failed when launching its retry workflow fails.
    pub async fn revert_audit_run_retry(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
        prev_audit_status: &str,
        prev_run_error: &str,
    ) -> Result<(), StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        let clean_node = normalize_node_key(node_key)?;
        let mut tx = self.pool.begin().await?;
        let current_status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        let sanitized = sanitize_audit_error(prev_run_error);
        let clean_err = if sanitized.is_empty() {
            "reviewer run failed".to_string()
        } else {
            sanitized
        };
        let res = sqlx::query(
            "UPDATE review_audit_runs
             SET status = $3,
                 stage_message = 'Failed',
                 error_message = $4,
                 finished_at = COALESCE(finished_at, NOW()),
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2 AND status = $5",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .bind(audit_run_status_str(ReviewAuditRunStatus::Failed))
        .bind(clean_err)
        .bind(audit_run_status_str(ReviewAuditRunStatus::Queued))
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() > 0
            && current_status == ReviewAuditStatus::Reviewing
            && !prev_audit_status.trim().is_empty()
        {
            sqlx::query("UPDATE review_audits SET status = $2, updated_at = NOW() WHERE id = $1")
                .bind(clean_audit)
                .bind(prev_audit_status.trim())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Returns the actionable audit wakeup event for a connecting implementing agent.
    pub async fn get_pending_audit_wakeup(
        &self,
        review_id: &str,
    ) -> Result<Option<PendingAuditWakeup>, StoreError> {
        let clean_review = review_id.trim();
        if clean_review.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id is required".to_string(),
            ));
        }
        let row: Option<(String, i32, String, i64)> = sqlx::query_as(
            "WITH latest_ready AS (
                 SELECT revision
                 FROM review_revisions
                 WHERE review_id = $1 AND status = 'ready'
                 ORDER BY revision DESC
                 LIMIT 1
             ),
             latest_audit AS (
                 SELECT a.id, a.revision, a.status
                 FROM review_audits a
                 JOIN latest_ready lr ON lr.revision = a.revision
                 WHERE a.review_id = $1
                 ORDER BY a.created_at DESC, a.id DESC
                 LIMIT 1
             )
             SELECT la.id, la.revision, la.status,
                    (SELECT COUNT(*)
                     FROM review_findings f
                     WHERE f.audit_id = la.id
                       AND f.human_decision = 'approved'
                       AND f.fixed_in_revision = 0)
             FROM latest_audit la",
        )
        .bind(clean_review)
        .fetch_optional(&self.pool)
        .await?;
        let Some((audit_id, revision, status_raw, unfixed_approved)) = row else {
            return Ok(None);
        };
        let wakeup = match parse_audit_status(&status_raw)? {
            ReviewAuditStatus::AwaitingTriage => Some(PendingAuditWakeup {
                event: "agent_review.ready_for_triage".to_string(),
                audit_id,
                revision,
                audit_status: status_raw,
            }),
            ReviewAuditStatus::FixesApproved if unfixed_approved > 0 => Some(PendingAuditWakeup {
                event: "findings.fix_approved".to_string(),
                audit_id,
                revision,
                audit_status: status_raw,
            }),
            _ => None,
        };
        Ok(wakeup)
    }
}

pub(crate) async fn lock_audit_status(
    tx: &mut Transaction<'_, Postgres>,
    review_id: &str,
    audit_id: &str,
) -> Result<ReviewAuditStatus, StoreError> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE",
    )
    .bind(audit_id)
    .bind(review_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((status_raw,)) = row else {
        return Err(StoreError::NotFound(format!(
            "audit \"{audit_id}\" not found on review \"{review_id}\""
        )));
    };
    parse_audit_status(&status_raw)
}

pub(crate) async fn load_audit_detail_tx(
    tx: &mut Transaction<'_, Postgres>,
    audit_id: &str,
) -> Result<ReviewAuditDetailResponse, StoreError> {
    let row = sqlx::query(
        "SELECT id, review_id, revision, mode, base_revision, workflow_id, workflow_run_id,
                status, triage_summary_md, error_message, graph_edges_json, created_at, updated_at
         FROM review_audits
         WHERE id = $1",
    )
    .bind(audit_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Err(StoreError::NotFound(format!(
            "audit \"{audit_id}\" not found"
        )));
    };
    let audit = decode_audit_row(&row)?;
    let runs = list_audit_runs_tx(tx, audit_id).await?;
    let findings = list_findings_tx(tx, audit_id).await?;
    Ok(ReviewAuditDetailResponse {
        audit,
        runs,
        findings,
        workflow_url: String::new(),
    })
}

async fn list_audit_runs_tx(
    tx: &mut Transaction<'_, Postgres>,
    audit_id: &str,
) -> Result<Vec<ReviewAuditRun>, StoreError> {
    let rows = sqlx::query(
        "SELECT id, audit_id, reviewer, node_key, node_kind, label, status, stage_message,
                session_id, summary_md, error_message, model, reasoning_effort, focus_md,
                target_bundles, assigned_skills, raw_finding_count, skip_reason,
                (prompt_md <> '') AS has_prompt, started_at, finished_at, updated_at
         FROM review_audit_runs
         WHERE audit_id = $1
         ORDER BY id ASC",
    )
    .bind(audit_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(decode_audit_run_row).collect()
}

async fn list_findings_tx(
    tx: &mut Transaction<'_, Postgres>,
    audit_id: &str,
) -> Result<Vec<ReviewFinding>, StoreError> {
    let rows = sqlx::query(
        "SELECT id, audit_id, review_id, revision, reviewer, node_key, duplicate_of_id,
                severity, likelihood, category, file_path, side, start_line, end_line,
                code_snippet, title, body_md, trigger_md, suggested_fix_md, references_json,
                triage_status, main_agent_note, human_decision, fixed_in_revision,
                found_by_nodes, anchor_verified, created_at, updated_at
         FROM review_findings
         WHERE audit_id = $1
         ORDER BY id ASC",
    )
    .bind(audit_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(decode_finding_row).collect()
}

async fn load_prior_sessions_tx(
    tx: &mut Transaction<'_, Postgres>,
    review_id: &str,
    revision_bound: i32,
    inclusive: bool,
) -> Result<HashMap<String, String>, StoreError> {
    let sql = if inclusive {
        "SELECT DISTINCT ON (r.node_key) r.node_key, r.session_id
         FROM review_audit_runs r
         JOIN review_audits a ON a.id = r.audit_id
         WHERE a.review_id = $1
           AND ($2 <= 0 OR a.revision <= $2)
           AND r.session_id <> ''
           AND r.node_kind IN ('reviewer', 'specialist')
         ORDER BY r.node_key, a.revision DESC, r.updated_at DESC, r.id DESC"
    } else {
        "SELECT DISTINCT ON (r.node_key) r.node_key, r.session_id
         FROM review_audit_runs r
         JOIN review_audits a ON a.id = r.audit_id
         WHERE a.review_id = $1
           AND ($2 <= 0 OR a.revision < $2)
           AND r.session_id <> ''
           AND r.node_kind IN ('reviewer', 'specialist')
         ORDER BY r.node_key, a.revision DESC, r.updated_at DESC, r.id DESC"
    };
    let rows: Vec<(String, String)> = sqlx::query_as(sql)
        .bind(review_id)
        .bind(revision_bound)
        .fetch_all(&mut **tx)
        .await?;

    let mut sessions = HashMap::with_capacity(rows.len());
    for (node_key, session_id) in rows {
        let canonical = match node_key.as_str() {
            "codex" => NODE_KEY_CODEX_FULL,
            "agy" => NODE_KEY_AGY_GENERAL,
            other => other,
        };
        if canonical == node_key {
            sessions.insert(node_key, session_id);
        } else {
            sessions.entry(canonical.to_string()).or_insert(session_id);
        }
    }
    Ok(sessions)
}

async fn upsert_run_seed_tx(
    tx: &mut Transaction<'_, Postgres>,
    audit_id: &str,
    seed: &AuditRunSeed,
) -> Result<(), StoreError> {
    let resolved = resolve_node_key_and_reviewer(&seed.node_key, &seed.reviewer)?;
    let label = if seed.label.trim().is_empty() {
        resolved.node_key.as_str()
    } else {
        seed.label.trim()
    };
    sqlx::query(
        "INSERT INTO review_audit_runs (
            audit_id, reviewer, node_key, node_kind, label, status,
            model, reasoning_effort, focus_md, target_bundles, assigned_skills, skip_reason,
            started_at, finished_at
        ) VALUES (
            $1, $2, $3, $4, $5, $6,
            $7, $8, $9, $10, $11, $12,
            CASE WHEN $6 IN ('running', 'completed', 'failed') THEN NOW() ELSE NULL END,
            CASE WHEN $6 IN ('completed', 'failed', 'cancelled', 'skipped') THEN NOW() ELSE NULL END
        )
        ON CONFLICT (audit_id, node_key) DO UPDATE SET
            reviewer = EXCLUDED.reviewer,
            node_kind = EXCLUDED.node_kind,
            label = CASE WHEN EXCLUDED.label <> '' THEN EXCLUDED.label ELSE review_audit_runs.label END,
            model = CASE WHEN EXCLUDED.model <> '' THEN EXCLUDED.model ELSE review_audit_runs.model END,
            reasoning_effort = CASE WHEN EXCLUDED.reasoning_effort <> '' THEN EXCLUDED.reasoning_effort ELSE review_audit_runs.reasoning_effort END,
            focus_md = CASE WHEN EXCLUDED.focus_md <> '' THEN EXCLUDED.focus_md ELSE review_audit_runs.focus_md END,
            target_bundles = CASE WHEN cardinality(EXCLUDED.target_bundles) > 0 THEN EXCLUDED.target_bundles ELSE review_audit_runs.target_bundles END,
            assigned_skills = CASE WHEN cardinality(EXCLUDED.assigned_skills) > 0 THEN EXCLUDED.assigned_skills ELSE review_audit_runs.assigned_skills END,
            skip_reason = CASE WHEN EXCLUDED.status = 'skipped' THEN EXCLUDED.skip_reason ELSE review_audit_runs.skip_reason END,
            status = CASE WHEN review_audit_runs.status = 'queued' THEN EXCLUDED.status ELSE review_audit_runs.status END,
            started_at = CASE WHEN review_audit_runs.status = 'queued' AND EXCLUDED.status IN ('running', 'completed', 'failed') THEN COALESCE(review_audit_runs.started_at, NOW()) ELSE review_audit_runs.started_at END,
            finished_at = CASE WHEN review_audit_runs.status = 'queued' AND EXCLUDED.status IN ('completed', 'failed', 'cancelled', 'skipped') THEN NOW() ELSE review_audit_runs.finished_at END,
            updated_at = NOW()",
    )
    .bind(audit_id)
    .bind(&resolved.reviewer)
    .bind(&resolved.node_key)
    .bind(audit_node_kind_str(seed.node_kind))
    .bind(label)
    .bind(audit_run_status_str(seed.status))
    .bind(seed.model.trim())
    .bind(seed.reasoning_effort.trim())
    .bind(seed.focus_md.trim())
    .bind(&seed.target_bundles)
    .bind(&seed.assigned_skills)
    .bind(sanitize_audit_error(&seed.skip_reason))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn flatten_duplicate_edges(
    sorted_ids: &[i64],
    raw_dup_of: &HashMap<i64, i64>,
    protected: &HashSet<i64>,
) -> HashMap<i64, i64> {
    let mut dup_of = HashMap::with_capacity(raw_dup_of.len());
    for &id in sorted_ids {
        if !raw_dup_of.contains_key(&id) {
            continue;
        }
        let mut chain = Vec::new();
        let mut seen = HashMap::new();
        let mut cur = id;
        let root = loop {
            if let Some(&idx) = seen.get(&cur) {
                let mut cycle_root = cur;
                for &cid in &chain[idx..] {
                    if cid < cycle_root {
                        cycle_root = cid;
                    }
                }
                break cycle_root;
            }
            seen.insert(cur, chain.len());
            chain.push(cur);
            match raw_dup_of.get(&cur) {
                Some(&next) => cur = next,
                None => break cur,
            }
        };
        if id != root && !protected.contains(&id) {
            dup_of.insert(id, root);
        }
    }
    dup_of
}

fn collect_review_file_paths(files: &[ReviewFile]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for file in files {
        if file.change_type == FileChangeType::Context
            || !file.omitted_reason.trim().is_empty()
            || is_review_lockfile(&file.path)
        {
            continue;
        }
        let trimmed = file.path.trim();
        if !trimmed.is_empty() {
            set.insert(trimmed.to_string());
        }
    }
    set.into_iter().collect()
}

fn collect_review_languages(files: &[ReviewFile]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for file in files {
        if file.change_type == FileChangeType::Context
            || !file.omitted_reason.trim().is_empty()
            || is_review_lockfile(&file.path)
        {
            continue;
        }
        let raw = if file.language.trim().is_empty() {
            infer_review_language(&file.path)
        } else {
            file.language.trim()
        };
        if raw.is_empty() {
            continue;
        }
        if let Ok(lang) = normalize_language(raw) {
            set.insert(lang);
        }
    }
    set.into_iter().collect()
}

fn decode_audit_row(row: &PgRow) -> Result<ReviewAudit, StoreError> {
    let mode_raw: String = row.try_get("mode")?;
    let status_raw: String = row.try_get("status")?;
    let edges_val: serde_json::Value = row.try_get("graph_edges_json")?;
    let graph_edges: Vec<ReviewAuditGraphEdge> = if edges_val.is_null() {
        Vec::new()
    } else {
        serde_json::from_value(edges_val)?
    };
    Ok(ReviewAudit {
        id: row.try_get("id")?,
        review_id: row.try_get("review_id")?,
        revision: row.try_get("revision")?,
        mode: parse_audit_mode(&mode_raw)?,
        base_revision: row.try_get("base_revision")?,
        workflow_id: row.try_get("workflow_id")?,
        workflow_run_id: row.try_get("workflow_run_id")?,
        status: parse_audit_status(&status_raw)?,
        triage_summary_md: row.try_get("triage_summary_md")?,
        error_message: row.try_get("error_message")?,
        graph_edges,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn decode_audit_run_row(row: &PgRow) -> Result<ReviewAuditRun, StoreError> {
    let kind_raw: String = row.try_get("node_kind")?;
    let status_raw: String = row.try_get("status")?;
    Ok(ReviewAuditRun {
        id: row.try_get("id")?,
        audit_id: row.try_get("audit_id")?,
        reviewer: row.try_get("reviewer")?,
        node_key: row.try_get("node_key")?,
        node_kind: parse_audit_node_kind(&kind_raw)?,
        label: row.try_get("label")?,
        model: row.try_get("model")?,
        reasoning_effort: row.try_get("reasoning_effort")?,
        focus_md: row.try_get("focus_md")?,
        target_bundles: row.try_get("target_bundles")?,
        assigned_skills: row.try_get("assigned_skills")?,
        raw_finding_count: row.try_get("raw_finding_count")?,
        skip_reason: row.try_get("skip_reason")?,
        status: parse_audit_run_status(&status_raw)?,
        stage_message: row.try_get("stage_message")?,
        session_id: row.try_get("session_id")?,
        summary_md: row.try_get("summary_md")?,
        error_message: row.try_get("error_message")?,
        has_prompt: row.try_get("has_prompt")?,
        started_at: row.try_get("started_at")?,
        finished_at: row.try_get("finished_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

fn decode_finding_row(row: &PgRow) -> Result<ReviewFinding, StoreError> {
    let sev_raw: String = row.try_get("severity")?;
    let lik_raw: String = row.try_get("likelihood")?;
    let cat_raw: String = row.try_get("category")?;
    let side_raw: String = row.try_get("side")?;
    let tri_raw: String = row.try_get("triage_status")?;
    let dec_raw: String = row.try_get("human_decision")?;
    let refs_val: serde_json::Value = row.try_get("references_json")?;
    let references: Vec<ReviewFindingReference> = if refs_val.is_null() {
        Vec::new()
    } else {
        serde_json::from_value(refs_val)?
    };
    Ok(ReviewFinding {
        id: row.try_get("id")?,
        audit_id: row.try_get("audit_id")?,
        review_id: row.try_get("review_id")?,
        revision: row.try_get("revision")?,
        reviewer: row.try_get("reviewer")?,
        node_key: row.try_get("node_key")?,
        found_by_nodes: row.try_get("found_by_nodes")?,
        anchor_verified: row.try_get("anchor_verified")?,
        duplicate_of_id: row.try_get("duplicate_of_id")?,
        severity: parse_finding_severity(&sev_raw)?,
        likelihood: parse_finding_likelihood(&lik_raw)?,
        category: parse_finding_category(&cat_raw)?,
        file_path: row.try_get("file_path")?,
        side: parse_finding_side(&side_raw)?,
        start_line: row.try_get("start_line")?,
        end_line: row.try_get("end_line")?,
        code_snippet: row.try_get("code_snippet")?,
        title: row.try_get("title")?,
        body_md: row.try_get("body_md")?,
        trigger_md: row.try_get("trigger_md")?,
        suggested_fix_md: row.try_get("suggested_fix_md")?,
        references,
        triage_status: parse_triage_status(&tri_raw)?,
        main_agent_note: row.try_get("main_agent_note")?,
        human_decision: parse_human_decision(&dec_raw)?,
        fixed_in_revision: row.try_get("fixed_in_revision")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}
