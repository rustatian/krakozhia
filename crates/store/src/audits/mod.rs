//! Audit lifecycle, lookup, cancellation, and finalization persistence.

use std::collections::HashMap;

use krakozhia_protocol::audit::{
    AuditRunSeed, FailedReviewerRun, ReviewAudit, ReviewAuditDetailResponse, ReviewAuditGraphEdge,
    ReviewAuditMode, ReviewAuditNodeKind, ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus,
    ReviewerScope, StartAuditRequest,
};
use krakozhia_protocol::finding::ReviewFinding;
use krakozhia_protocol::review::{ReviewStatus, RevisionStatus};
use sqlx::{Postgres, Row, Transaction};

use self::decode::{decode_audit_row, decode_audit_run_row, decode_finding_row};
pub use self::prompts::{RecordedPrompt, StoredPromptRecord};
pub use self::runs::{CommitNodeResultParams, RecordNodeFailureParams, ResetAuditRunResult};
pub use self::triage::MarkFindingsFixedResult;
use crate::{
    Store, StoreError, generate_prefixed_id, parse_enum, resolve_node_key_and_reviewer,
    sanitize_audit_error,
};

pub(crate) mod decode;
mod prompts;
mod runs;
mod synthesis;
mod triage;

/// Result returned by idempotent audit transitions guarded with `IS DISTINCT FROM`.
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

impl Store {
    /// Creates an audit row with persisted `reviewer_scope` and initial node rows.
    pub async fn create_audit(
        &self,
        review_id: &str,
        req: &StartAuditRequest,
        scope: ReviewerScope,
        initial_runs: &[AuditRunSeed],
        graph_edges: &[ReviewAuditGraphEdge],
        only_if_first_for_revision: bool,
    ) -> Result<CreateAuditResult, StoreError> {
        let clean_review = review_id.trim();
        if clean_review.is_empty() || req.revision < 0 || req.base_revision < 0 {
            return Err(StoreError::InvalidArgument(
                "review_id and non-negative revisions are required".to_string(),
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
        if parse_enum::<ReviewStatus>(&review_status_raw)? == ReviewStatus::Archived {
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
        if parse_enum::<RevisionStatus>(&rev_status_raw)? != RevisionStatus::Ready {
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
        let prior_sessions = load_prior_sessions_tx(&mut tx, clean_review, target_rev).await?;

        let audit_id = generate_prefixed_id("aud_");
        let workflow_id = format!("review-audit-{audit_id}");
        let edges_json = serde_json::to_value(graph_edges)?;

        sqlx::query(
            "INSERT INTO review_audits (
                id, review_id, revision, mode, reviewer_scope, base_revision,
                workflow_id, status, graph_edges_json
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(&audit_id)
        .bind(clean_review)
        .bind(target_rev)
        .bind(mode.as_str())
        .bind(scope.as_str())
        .bind(base_revision)
        .bind(&workflow_id)
        .bind(ReviewAuditStatus::Queued.as_str())
        .bind(edges_json)
        .execute(&mut *tx)
        .await?;

        for seed in initial_runs {
            self::runs::upsert_run_seed_tx(&mut tx, &audit_id, seed).await?;
        }
        let detail = load_audit_detail_tx(&mut tx, &audit_id).await?;
        tx.commit().await?;
        Ok(CreateAuditResult {
            created: true,
            detail: Some(detail),
            prior_sessions,
        })
    }

    /// Lists audits for `review_id` newest first.
    pub async fn list_audits(&self, review_id: &str) -> Result<Vec<ReviewAudit>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, review_id, revision, mode, reviewer_scope, base_revision, workflow_id,
                    workflow_run_id, status, triage_summary_md, error_message, graph_edges_json,
                    created_at, updated_at
             FROM review_audits
             WHERE review_id = $1
             ORDER BY created_at DESC, id DESC",
        )
        .bind(review_id.trim())
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(decode_audit_row).collect()
    }

    /// Loads one audit detail record including runs and findings.
    pub async fn get_audit_detail(
        &self,
        review_id: &str,
        audit_id: &str,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let mut tx = self.pool.begin().await?;
        let exists: Option<(String,)> =
            sqlx::query_as("SELECT review_id FROM review_audits WHERE id = $1")
                .bind(audit_id.trim())
                .fetch_optional(&mut *tx)
                .await?;
        let Some((found_review_id,)) = exists else {
            return Err(StoreError::NotFound(format!(
                "audit \"{audit_id}\" not found"
            )));
        };
        if !review_id.trim().is_empty() && found_review_id != review_id.trim() {
            return Err(StoreError::NotFound(format!(
                "audit \"{audit_id}\" not found on review \"{review_id}\""
            )));
        }
        let detail = load_audit_detail_tx(&mut tx, audit_id.trim()).await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Loads the newest audit detail for `review_id`, optionally filtered by `revision`.
    pub async fn get_latest_audit(
        &self,
        review_id: &str,
        revision: Option<i32>,
    ) -> Result<Option<ReviewAuditDetailResponse>, StoreError> {
        let rev = revision.unwrap_or(0);
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT id FROM review_audits
             WHERE review_id = $1 AND ($2 <= 0 OR revision = $2)
             ORDER BY created_at DESC, id DESC
             LIMIT 1",
        )
        .bind(review_id.trim())
        .bind(rev)
        .fetch_optional(&self.pool)
        .await?;
        let Some((audit_id,)) = row else {
            return Ok(None);
        };
        Ok(Some(self.get_audit_detail(review_id, &audit_id).await?))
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
        let mut tx = self.pool.begin().await?;
        let status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if !status.is_terminal() {
            sqlx::query(
                "UPDATE review_audits
                 SET status = $2,
                     error_message = CASE WHEN $3 <> '' THEN $3 ELSE error_message END,
                     updated_at = NOW()
                 WHERE id = $1",
            )
            .bind(clean_audit)
            .bind(ReviewAuditStatus::Cancelled.as_str())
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
            .bind(ReviewAuditRunStatus::Cancelled.as_str())
            .execute(&mut *tx)
            .await?;
        }
        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Lists non-terminal audits for a review, optionally before `before_revision`.
    pub async fn list_active_audits_for_review(
        &self,
        review_id: &str,
        before_revision: Option<i32>,
    ) -> Result<Vec<ReviewAudit>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, review_id, revision, mode, reviewer_scope, base_revision, workflow_id,
                    workflow_run_id, status, triage_summary_md, error_message, graph_edges_json,
                    created_at, updated_at
             FROM review_audits
             WHERE review_id = $1
               AND ($2 <= 0 OR revision < $2)
               AND status NOT IN ('completed', 'failed', 'cancelled')
             ORDER BY created_at DESC, id DESC",
        )
        .bind(review_id.trim())
        .bind(before_revision.unwrap_or(0))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(decode_audit_row).collect()
    }

    /// Returns the owning `review_id` for `audit_id`.
    pub async fn get_audit_review_id(&self, audit_id: &str) -> Result<String, StoreError> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT review_id FROM review_audits WHERE id = $1")
                .bind(audit_id.trim())
                .fetch_optional(&self.pool)
                .await?;
        row.map(|r| r.0)
            .ok_or_else(|| StoreError::NotFound(format!("audit \"{audit_id}\" not found")))
    }

    /// Records the Temporal `workflow_run_id` on an audit row.
    pub async fn set_audit_workflow_run(
        &self,
        audit_id: &str,
        workflow_run_id: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE review_audits
             SET workflow_run_id = $2, updated_at = NOW()
             WHERE id = $1 AND workflow_run_id IS DISTINCT FROM $2",
        )
        .bind(audit_id.trim())
        .bind(workflow_run_id.trim())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Returns the newest non-empty session ID per `node_key` on revisions before `revision`.
    pub async fn latest_prior_sessions(
        &self,
        review_id: &str,
        revision: i32,
    ) -> Result<HashMap<String, String>, StoreError> {
        let mut tx = self.pool.begin().await?;
        let sessions = load_prior_sessions_tx(&mut tx, review_id.trim(), revision).await?;
        tx.commit().await?;
        Ok(sessions)
    }

    /// Returns an actionable wakeup event for the newest relevant audit, if any.
    pub async fn get_pending_audit_wakeup(
        &self,
        review_id: &str,
    ) -> Result<Option<PendingAuditWakeup>, StoreError> {
        let row: Option<(String, i32, String)> = sqlx::query_as(
            "SELECT id, revision, status
             FROM review_audits
             WHERE review_id = $1 AND status IN ('awaiting_triage', 'fixes_approved')
             ORDER BY created_at DESC, id DESC
             LIMIT 1",
        )
        .bind(review_id.trim())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(audit_id, revision, audit_status)| {
            let event = if audit_status == "fixes_approved" {
                "findings.fix_approved"
            } else {
                "agent_review.ready_for_triage"
            };
            PendingAuditWakeup {
                event: event.to_string(),
                audit_id,
                revision,
                audit_status,
            }
        }))
    }

    /// Reconciles failed reviewers and transitions audit status idempotently.
    pub async fn finalize_audit(
        &self,
        review_id: &str,
        audit_id: &str,
        failed_reviewers: &[FailedReviewerRun],
    ) -> Result<AuditTransitionResult, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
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

        let mut changed = false;
        for failed in failed_reviewers {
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
            .bind(ReviewAuditRunStatus::Failed.as_str())
            .bind(err_msg)
            .execute(&mut *tx)
            .await?;
            changed |= res.rows_affected() > 0;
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
                   status IS DISTINCT FROM $2
                   OR ($3 <> '' AND error_message IS DISTINCT FROM $3)
                   OR ($4 <> '' AND triage_summary_md = '')
               )",
        )
        .bind(clean_audit)
        .bind(next_status.as_str())
        .bind(err_msg)
        .bind(triage_summary)
        .execute(&mut *tx)
        .await?;
        changed |= audit_res.rows_affected() > 0;

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(AuditTransitionResult { detail, changed })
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
    let Some((raw,)) = row else {
        return Err(StoreError::NotFound(format!(
            "audit \"{audit_id}\" not found on review \"{review_id}\""
        )));
    };
    parse_enum(&raw)
}

pub(crate) async fn load_audit_detail_tx(
    tx: &mut Transaction<'_, Postgres>,
    audit_id: &str,
) -> Result<ReviewAuditDetailResponse, StoreError> {
    let row = sqlx::query(
        "SELECT id, review_id, revision, mode, reviewer_scope, base_revision, workflow_id,
                workflow_run_id, status, triage_summary_md, error_message, graph_edges_json,
                created_at, updated_at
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

pub(crate) async fn list_audit_runs_tx(
    tx: &mut Transaction<'_, Postgres>,
    audit_id: &str,
) -> Result<Vec<ReviewAuditRun>, StoreError> {
    let rows = sqlx::query(
        "SELECT id, audit_id, reviewer, node_key, node_kind, label, model, reasoning_effort,
                focus_md, target_bundles, assigned_skills, raw_finding_count, skip_reason,
                status, stage_message, session_id, summary_md, error_message,
                EXISTS (
                    SELECT 1 FROM review_audit_prompt_history p
                    WHERE p.audit_id = review_audit_runs.audit_id
                      AND p.node_key = review_audit_runs.node_key
                ) AS has_prompt,
                started_at, finished_at, updated_at
         FROM review_audit_runs
         WHERE audit_id = $1
         ORDER BY id ASC",
    )
    .bind(audit_id)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter().map(decode_audit_run_row).collect()
}

pub(crate) async fn list_findings_tx(
    tx: &mut Transaction<'_, Postgres>,
    audit_id: &str,
) -> Result<Vec<ReviewFinding>, StoreError> {
    let rows = sqlx::query(
        "SELECT id, audit_id, review_id, revision, reviewer, node_key, found_by_nodes,
                anchor_verified, duplicate_of_id, severity, likelihood, category,
                file_path, side, start_line, end_line, code_snippet, title, body_md,
                trigger_md, suggested_fix_md, references_json, triage_status,
                main_agent_note, human_decision, fixed_in_revision, created_at, updated_at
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
    before_revision: i32,
) -> Result<HashMap<String, String>, StoreError> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (r.node_key) r.node_key, r.session_id
         FROM review_audit_runs r
         JOIN review_audits a ON a.id = r.audit_id
         WHERE a.review_id = $1
           AND a.revision < $2
           AND r.session_id <> ''
         ORDER BY r.node_key, a.revision DESC, r.updated_at DESC, r.id DESC",
    )
    .bind(review_id)
    .bind(before_revision)
    .fetch_all(&mut **tx)
    .await?;
    let mut map = HashMap::with_capacity(rows.len());
    for row in rows {
        map.insert(row.try_get("node_key")?, row.try_get("session_id")?);
    }
    Ok(map)
}
