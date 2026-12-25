//! Idempotent audit graph patch, node commit, failure, anchor batch, and retry operations.

use krakozhia_protocol::audit::{
    AuditRunSeed, ReviewAuditDetailResponse, ReviewAuditGraphEdge, ReviewAuditPromptPhase,
    ReviewAuditRunStatus, ReviewAuditStatus,
};
use krakozhia_protocol::finding::{
    RawFindingInput, ReviewFindingHumanDecision, ReviewFindingTriageStatus,
};
use sqlx::{Postgres, Transaction};

use super::prompts::insert_prompt_key_tx;
use super::{AuditTransitionResult, load_audit_detail_tx, lock_audit_status};
use crate::anchors::anchor_and_normalize_finding;
use crate::reviews::load_review_files_tx;
use crate::{
    Store, StoreError, normalize_code_references, normalize_node_key, normalize_string_list,
    resolve_node_key_and_reviewer, sanitize_audit_error,
};

/// Parameters for atomically committing one completed reviewer or specialist node result.
#[derive(Debug, Clone)]
pub struct CommitNodeResultParams {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Audited revision number.
    pub revision: i32,
    /// Graph node key.
    pub node_key: String,
    /// Reviewer queue slug (`agy` or `codex`).
    pub reviewer: String,
    /// Latest CLI session ID.
    pub session_id: String,
    /// Reviewer summary Markdown.
    pub summary_md: String,
    /// Raw findings emitted by the reviewer.
    pub findings: Vec<RawFindingInput>,
    /// Optional RustFS prompt archive key.
    pub prompt_key: String,
}

/// Parameters for atomically recording one terminal node failure and optional prompt archive key.
#[derive(Debug, Clone)]
pub struct RecordNodeFailureParams {
    /// Review identifier.
    pub review_id: String,
    /// Audit identifier.
    pub audit_id: String,
    /// Graph node key.
    pub node_key: String,
    /// Reviewer queue slug.
    pub reviewer: String,
    /// Prompt phase for optional `prompt_key` recording.
    pub phase: ReviewAuditPromptPhase,
    /// Redacted terminal error message.
    pub error: String,
    /// Optional CLI session ID captured before failure.
    pub session_id: String,
    /// Optional RustFS prompt archive key uploaded before failure.
    pub prompt_key: String,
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

impl Store {
    /// Atomically applies graph edges and node upserts in one transaction with `IS DISTINCT FROM`.
    pub async fn apply_graph_patch(
        &self,
        review_id: &str,
        audit_id: &str,
        runs: &[AuditRunSeed],
        edges: &[ReviewAuditGraphEdge],
        planner_prompt_key: Option<&str>,
    ) -> Result<AuditTransitionResult, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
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

        let mut changed = false;
        let edges_json = serde_json::to_value(edges)?;
        let edge_res = sqlx::query(
            "UPDATE review_audits
             SET graph_edges_json = $2,
                 status = CASE WHEN status = 'queued' THEN 'reviewing' ELSE status END,
                 updated_at = NOW()
             WHERE id = $1
               AND (graph_edges_json IS DISTINCT FROM $2 OR status = 'queued')",
        )
        .bind(clean_audit)
        .bind(edges_json)
        .execute(&mut *tx)
        .await?;
        changed |= edge_res.rows_affected() > 0;

        for seed in runs {
            changed |= upsert_run_seed_tx(&mut tx, clean_audit, seed).await?;
        }
        if let Some(key) = planner_prompt_key.map(str::trim).filter(|k| !k.is_empty()) {
            insert_prompt_key_tx(
                &mut tx,
                clean_audit,
                "planner",
                ReviewAuditPromptPhase::Planner,
                key,
            )
            .await?;
        }

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(AuditTransitionResult { detail, changed })
    }

    /// Inserts findings, updates run status, and records prompt archive key in one transaction.
    pub async fn commit_node_result(
        &self,
        params: &CommitNodeResultParams,
    ) -> Result<AuditTransitionResult, StoreError> {
        let clean_review = params.review_id.trim();
        let clean_audit = params.audit_id.trim();
        let resolved = resolve_node_key_and_reviewer(&params.node_key, &params.reviewer)?;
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

        let current_status: Option<(String,)> = sqlx::query_as(
            "SELECT status FROM review_audit_runs WHERE audit_id = $1 AND node_key = $2 FOR UPDATE",
        )
        .bind(clean_audit)
        .bind(&resolved.node_key)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((current_status,)) = current_status else {
            return Err(StoreError::NotFound(format!(
                "audit run {clean_audit}/{}: not found",
                resolved.node_key
            )));
        };
        if current_status == "completed" {
            let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
            tx.commit().await?;
            return Ok(AuditTransitionResult {
                detail,
                changed: false,
            });
        }

        let files = load_review_files_tx(&mut tx, clean_review, params.revision).await?;
        sqlx::query("DELETE FROM review_findings WHERE audit_id = $1 AND node_key = $2")
            .bind(clean_audit)
            .bind(&resolved.node_key)
            .execute(&mut *tx)
            .await?;

        let raw_count = i32::try_from(params.findings.len()).unwrap_or(i32::MAX);
        for raw in &params.findings {
            let anchored = anchor_and_normalize_finding(raw, &files);
            let refs = normalize_code_references(&raw.references)?;
            let refs_json = serde_json::to_value(refs)?;
            let found_by = vec![resolved.node_key.clone()];
            sqlx::query(
                "INSERT INTO review_findings (
                    audit_id, review_id, revision, reviewer, node_key, found_by_nodes,
                    anchor_verified, severity, likelihood, category, file_path, side,
                    start_line, end_line, code_snippet, title, body_md, trigger_md,
                    suggested_fix_md, references_json, triage_status, human_decision
                ) VALUES (
                    $1, $2, $3, $4, $5, $6,
                    $7, $8, $9, $10, $11, $12,
                    $13, $14, $15, $16, $17, $18,
                    $19, $20, $21, $22
                )",
            )
            .bind(clean_audit)
            .bind(clean_review)
            .bind(params.revision)
            .bind(&resolved.reviewer)
            .bind(&resolved.node_key)
            .bind(&found_by)
            .bind(anchored.anchor_verified)
            .bind(raw.severity.as_str())
            .bind(raw.likelihood.as_str())
            .bind(raw.category.as_str())
            .bind(&anchored.file_path)
            .bind(anchored.side.as_str())
            .bind(anchored.start_line)
            .bind(anchored.end_line)
            .bind(&anchored.code_snippet)
            .bind(raw.title.trim())
            .bind(raw.body_md.trim())
            .bind(raw.trigger_md.trim())
            .bind(raw.suggested_fix_md.trim())
            .bind(refs_json)
            .bind(ReviewFindingTriageStatus::Pending.as_str())
            .bind(ReviewFindingHumanDecision::Pending.as_str())
            .execute(&mut *tx)
            .await?;
        }

        let run_res = sqlx::query(
            "UPDATE review_audit_runs
             SET status = $3,
                 stage_message = 'Completed',
                 session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
                 summary_md = CASE WHEN $5 <> '' THEN $5 ELSE summary_md END,
                 raw_finding_count = $6,
                 error_message = '',
                 started_at = COALESCE(started_at, NOW()),
                 finished_at = NOW(),
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2
               AND (
                   status IS DISTINCT FROM $3
                   OR raw_finding_count IS DISTINCT FROM $6
                   OR error_message <> ''
               )",
        )
        .bind(clean_audit)
        .bind(&resolved.node_key)
        .bind(ReviewAuditRunStatus::Completed.as_str())
        .bind(params.session_id.trim())
        .bind(params.summary_md.trim())
        .bind(raw_count)
        .execute(&mut *tx)
        .await?;

        if !params.prompt_key.trim().is_empty() {
            insert_prompt_key_tx(
                &mut tx,
                clean_audit,
                &resolved.node_key,
                ReviewAuditPromptPhase::Pass1,
                params.prompt_key.trim(),
            )
            .await?;
        }

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(AuditTransitionResult {
            detail,
            changed: run_res.rows_affected() > 0,
        })
    }

    /// Records a terminal node failure while preserving resumable `session_id` and `prompt_key`.
    pub async fn record_node_failure(
        &self,
        params: &RecordNodeFailureParams,
    ) -> Result<AuditTransitionResult, StoreError> {
        let clean_review = params.review_id.trim();
        let clean_audit = params.audit_id.trim();
        let resolved = resolve_node_key_and_reviewer(&params.node_key, &params.reviewer)?;
        let err_msg = sanitize_audit_error(&params.error);
        let session_id = params.session_id.trim();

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
                 stage_message = 'Failed',
                 session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
                 error_message = $5,
                 started_at = COALESCE(started_at, NOW()),
                 finished_at = COALESCE(finished_at, NOW()),
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2
               AND (
                   status IS DISTINCT FROM $3
                   OR error_message IS DISTINCT FROM $5
                   OR ($4 <> '' AND session_id IS DISTINCT FROM $4)
               )",
        )
        .bind(clean_audit)
        .bind(&resolved.node_key)
        .bind(ReviewAuditRunStatus::Failed.as_str())
        .bind(session_id)
        .bind(&err_msg)
        .execute(&mut *tx)
        .await?;

        if !params.prompt_key.trim().is_empty() {
            insert_prompt_key_tx(
                &mut tx,
                clean_audit,
                &resolved.node_key,
                params.phase,
                params.prompt_key.trim(),
            )
            .await?;
        }

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(AuditTransitionResult {
            detail,
            changed: res.rows_affected() > 0,
        })
    }

    /// Updates `anchor_verified` flags in one batched `UNNEST` statement.
    pub async fn set_finding_anchor_verifications(
        &self,
        review_id: &str,
        audit_id: &str,
        verdicts: &[(i64, bool)],
    ) -> Result<Option<ReviewAuditStatus>, StoreError> {
        if verdicts.is_empty() {
            return Ok(None);
        }
        let mut tx = self.pool.begin().await?;
        let audit_status = lock_audit_status(&mut tx, review_id.trim(), audit_id.trim()).await?;
        let ids: Vec<i64> = verdicts.iter().map(|v| v.0).collect();
        let flags: Vec<bool> = verdicts.iter().map(|v| v.1).collect();
        let res = sqlx::query(
            "UPDATE review_findings f
             SET anchor_verified = u.verified, updated_at = NOW()
             FROM UNNEST($2::bigint[], $3::boolean[]) AS u(id, verified)
             WHERE f.id = u.id AND f.audit_id = $1 AND f.anchor_verified IS DISTINCT FROM u.verified",
        )
        .bind(audit_id.trim())
        .bind(&ids)
        .bind(&flags)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((res.rows_affected() > 0).then_some(audit_status))
    }

    /// Re-queues one failed or cancelled node for retry and transitions audit back to `reviewing`.
    pub async fn reset_audit_run_for_retry(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
    ) -> Result<ResetAuditRunResult, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        let clean_node = normalize_node_key(node_key)?;
        let mut tx = self.pool.begin().await?;
        let audit_status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if matches!(
            audit_status,
            ReviewAuditStatus::FixesApproved | ReviewAuditStatus::Completed
        ) {
            return Err(StoreError::Conflict(format!(
                "cannot retry node on {} audit",
                audit_status.as_str()
            )));
        }

        let run_row: Option<(String, String)> = sqlx::query_as(
            "SELECT status, error_message FROM review_audit_runs
             WHERE audit_id = $1 AND node_key = $2 FOR UPDATE",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((run_status_raw, previous_run_error)) = run_row else {
            return Err(StoreError::NotFound(format!(
                "run \"{clean_node}\" not found on audit \"{clean_audit}\""
            )));
        };
        if !matches!(run_status_raw.as_str(), "failed" | "cancelled") {
            return Err(StoreError::Conflict(format!(
                "only failed or cancelled nodes can be retried (current: {run_status_raw})"
            )));
        }

        sqlx::query(
            "UPDATE review_audit_runs
             SET status = 'queued', stage_message = 'Queued for retry',
                 error_message = '', finished_at = NULL, updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE review_audits
             SET status = 'reviewing', error_message = '', updated_at = NOW()
             WHERE id = $1",
        )
        .bind(clean_audit)
        .execute(&mut *tx)
        .await?;

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(ResetAuditRunResult {
            detail,
            previous_audit_status: audit_status.as_str().to_string(),
            previous_run_error,
        })
    }

    /// Restores prior audit/run state if launching the retry Temporal workflow fails.
    pub async fn revert_audit_run_retry(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
        previous_audit_status: &str,
        previous_run_error: &str,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await?;
        let _ = lock_audit_status(&mut tx, review_id.trim(), audit_id.trim()).await?;
        sqlx::query(
            "UPDATE review_audit_runs
             SET status = 'failed', stage_message = 'Failed',
                 error_message = $3, finished_at = NOW(), updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2",
        )
        .bind(audit_id.trim())
        .bind(node_key.trim())
        .bind(sanitize_audit_error(previous_run_error))
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE review_audits SET status = $2, updated_at = NOW() WHERE id = $1")
            .bind(audit_id.trim())
            .bind(previous_audit_status)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}

pub(crate) async fn upsert_run_seed_tx(
    tx: &mut Transaction<'_, Postgres>,
    audit_id: &str,
    seed: &AuditRunSeed,
) -> Result<bool, StoreError> {
    let resolved = resolve_node_key_and_reviewer(&seed.node_key, &seed.reviewer)?;
    let bundles = normalize_string_list(&seed.target_bundles);
    let skills = normalize_string_list(&seed.assigned_skills);
    let label = if seed.label.trim().is_empty() {
        resolved.node_key.as_str()
    } else {
        seed.label.trim()
    };
    let res = sqlx::query(
        "INSERT INTO review_audit_runs (
            audit_id, reviewer, node_key, node_kind, label, model, reasoning_effort,
            focus_md, target_bundles, assigned_skills, skip_reason, status,
            stage_message, session_id, error_message
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
        ON CONFLICT (audit_id, node_key) DO UPDATE SET
            reviewer = EXCLUDED.reviewer,
            node_kind = EXCLUDED.node_kind,
            label = EXCLUDED.label,
            model = CASE WHEN EXCLUDED.model <> '' THEN EXCLUDED.model ELSE review_audit_runs.model END,
            reasoning_effort = CASE WHEN EXCLUDED.reasoning_effort <> '' THEN EXCLUDED.reasoning_effort ELSE review_audit_runs.reasoning_effort END,
            focus_md = CASE WHEN EXCLUDED.focus_md <> '' THEN EXCLUDED.focus_md ELSE review_audit_runs.focus_md END,
            target_bundles = CASE WHEN cardinality(EXCLUDED.target_bundles) > 0 THEN EXCLUDED.target_bundles ELSE review_audit_runs.target_bundles END,
            assigned_skills = CASE WHEN cardinality(EXCLUDED.assigned_skills) > 0 THEN EXCLUDED.assigned_skills ELSE review_audit_runs.assigned_skills END,
            skip_reason = EXCLUDED.skip_reason,
            status = EXCLUDED.status,
            stage_message = EXCLUDED.stage_message,
            session_id = CASE WHEN EXCLUDED.session_id <> '' THEN EXCLUDED.session_id ELSE review_audit_runs.session_id END,
            error_message = EXCLUDED.error_message,
            finished_at = CASE WHEN EXCLUDED.status IN ('completed', 'failed', 'cancelled', 'skipped')
                               THEN COALESCE(review_audit_runs.finished_at, NOW())
                               ELSE NULL END,
            updated_at = NOW()
        WHERE review_audit_runs.status IS DISTINCT FROM EXCLUDED.status
           OR review_audit_runs.skip_reason IS DISTINCT FROM EXCLUDED.skip_reason
           OR review_audit_runs.stage_message IS DISTINCT FROM EXCLUDED.stage_message
           OR review_audit_runs.error_message IS DISTINCT FROM EXCLUDED.error_message
           OR (EXCLUDED.model <> '' AND review_audit_runs.model IS DISTINCT FROM EXCLUDED.model)
           OR (EXCLUDED.reasoning_effort <> '' AND review_audit_runs.reasoning_effort IS DISTINCT FROM EXCLUDED.reasoning_effort)
           OR (cardinality(EXCLUDED.target_bundles) > 0 AND review_audit_runs.target_bundles IS DISTINCT FROM EXCLUDED.target_bundles)
           OR (cardinality(EXCLUDED.assigned_skills) > 0 AND review_audit_runs.assigned_skills IS DISTINCT FROM EXCLUDED.assigned_skills)
           OR (EXCLUDED.session_id <> '' AND review_audit_runs.session_id IS DISTINCT FROM EXCLUDED.session_id)
           OR (EXCLUDED.focus_md <> '' AND review_audit_runs.focus_md IS DISTINCT FROM EXCLUDED.focus_md)",
    )
    .bind(audit_id)
    .bind(&resolved.reviewer)
    .bind(&resolved.node_key)
    .bind(seed.node_kind.as_str())
    .bind(label)
    .bind(seed.model.trim())
    .bind(seed.reasoning_effort.trim())
    .bind(seed.focus_md.trim())
    .bind(&bundles)
    .bind(&skills)
    .bind(seed.skip_reason.trim())
    .bind(seed.status.as_str())
    .bind(seed.stage_message.trim())
    .bind(seed.session_id.trim())
    .bind(sanitize_audit_error(&seed.error_message))
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected() > 0)
}
