//! Finding triage, human fix-queue decisions, fix plans, and fix verification persistence.

use std::collections::{BTreeSet, HashMap};

use krakozhia_api::types::{
    MarkFindingsFixedRequest, ReviewAuditDetailResponse, ReviewAuditStatus,
    ReviewFindingHumanDecision, ReviewFindingTriageStatus, SetFindingDecisionRequest,
    StageConfirmedRequest, SubmitFixPlanRequest, TriageFindingsRequest,
};
use sqlx::{Postgres, Transaction};

use super::audits::{load_audit_detail_tx, lock_audit_status};
use super::{
    Store, StoreError, audit_status_str, finding_likelihood_str, human_decision_str,
    is_terminal_audit_status, scan_labeled_secrets, triage_status_str,
};

/// Result returned after marking findings fixed in a revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkFindingsFixedResult {
    /// Updated audit detail for the last affected audit.
    pub detail: ReviewAuditDetailResponse,
    /// True when at least one affected audit transitioned to `completed`.
    pub completed_audit: bool,
}

impl Store {
    /// Saves main-agent triage verdicts and advances the audit to `awaiting_human`.
    pub async fn triage_findings(
        &self,
        req: &TriageFindingsRequest,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let review_id = req.review_id.trim();
        let audit_id = req.audit_id.trim();
        if review_id.is_empty() || audit_id.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }
        let summary_md = req.summary_md.trim();
        scan_labeled_secrets("triage_summary_md", summary_md)?;

        let mut tx = self.pool.begin().await?;
        let audit_status = lock_audit_status(&mut tx, review_id, audit_id).await?;
        if matches!(
            audit_status,
            ReviewAuditStatus::Cancelled
                | ReviewAuditStatus::Failed
                | ReviewAuditStatus::FixesApproved
                | ReviewAuditStatus::Completed
        ) {
            return Err(StoreError::Conflict(format!(
                "cannot triage audit in {} status",
                audit_status_str(audit_status)
            )));
        }

        let mut effective_dups = load_audit_finding_dups(&mut tx, audit_id).await?;
        for decision in &req.decisions {
            if !effective_dups.contains_key(&decision.finding_id) {
                return Err(StoreError::InvalidArgument(format!(
                    "finding {} does not belong to audit {audit_id}",
                    decision.finding_id
                )));
            }
            if !matches!(
                decision.triage_status,
                ReviewFindingTriageStatus::Confirmed | ReviewFindingTriageStatus::Dismissed
            ) {
                return Err(StoreError::InvalidArgument(format!(
                    "finding {} triage_status must be confirmed or dismissed",
                    decision.finding_id
                )));
            }
            scan_labeled_secrets("main_agent_note", decision.main_agent_note.trim())?;
            if let Some(target) = decision.duplicate_of_id {
                if target == decision.finding_id {
                    return Err(StoreError::InvalidArgument(format!(
                        "finding {} cannot duplicate itself",
                        decision.finding_id
                    )));
                }
                if !effective_dups.contains_key(&target) {
                    return Err(StoreError::InvalidArgument(format!(
                        "duplicate_of_id {target} does not belong to audit {audit_id}"
                    )));
                }
            }
        }
        // Apply batch overrides onto persisted duplicate links to reject chains across updates.
        for decision in &req.decisions {
            effective_dups.insert(decision.finding_id, decision.duplicate_of_id);
        }
        for (&id, dup_opt) in &effective_dups {
            let Some(target) = dup_opt else {
                continue;
            };
            if *target == id {
                return Err(StoreError::InvalidArgument(format!(
                    "finding {id} cannot duplicate itself"
                )));
            }
            if effective_dups.get(target).is_some_and(Option::is_some) {
                return Err(StoreError::InvalidArgument(format!(
                    "finding {id} duplicate_of_id {target} cannot chain to another duplicate"
                )));
            }
        }

        for decision in &req.decisions {
            let likelihood_str = decision
                .likelihood
                .map(finding_likelihood_str)
                .unwrap_or("");
            sqlx::query(
                "UPDATE review_findings
                 SET triage_status = $2,
                     likelihood = CASE WHEN $3 <> '' THEN $3 ELSE likelihood END,
                     duplicate_of_id = $4,
                     main_agent_note = $5,
                     updated_at = NOW()
                 WHERE id = $1 AND audit_id = $6",
            )
            .bind(decision.finding_id)
            .bind(triage_status_str(decision.triage_status))
            .bind(likelihood_str)
            .bind(decision.duplicate_of_id)
            .bind(decision.main_agent_note.trim())
            .bind(audit_id)
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query(
            "UPDATE review_audits
             SET status = $2,
                 error_message = '',
                 triage_summary_md = CASE WHEN $3 <> '' THEN $3 ELSE triage_summary_md END,
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(audit_id)
        .bind(audit_status_str(ReviewAuditStatus::AwaitingHuman))
        .bind(summary_md)
        .execute(&mut *tx)
        .await?;

        let detail = load_audit_detail_tx(&mut tx, audit_id).await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Updates one primary finding's human fix-queue decision.
    pub async fn set_finding_decision(
        &self,
        finding_id: i64,
        req: &SetFindingDecisionRequest,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        if finding_id <= 0 {
            return Err(StoreError::InvalidArgument(
                "positive finding_id is required".to_string(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        let lookup: Option<(String, String)> = sqlx::query_as(
            "SELECT audit_id, review_id
             FROM review_findings
             WHERE id = $1",
        )
        .bind(finding_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((audit_id, review_id)) = lookup else {
            return Err(StoreError::NotFound(format!(
                "finding {finding_id} not found"
            )));
        };

        // Lock audit before finding to match triage_findings and mark_findings_fixed lock order.
        let audit_status = lock_audit_status(&mut tx, &review_id, &audit_id).await?;
        if is_terminal_audit_status(audit_status)
            || audit_status == ReviewAuditStatus::FixesApproved
        {
            return Err(StoreError::Conflict(format!(
                "cannot update finding decision on {} audit",
                audit_status_str(audit_status)
            )));
        }

        let dup_row: Option<(Option<i64>,)> = sqlx::query_as(
            "SELECT duplicate_of_id
             FROM review_findings
             WHERE id = $1 AND audit_id = $2
             FOR UPDATE",
        )
        .bind(finding_id)
        .bind(&audit_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((duplicate_of_id,)) = dup_row else {
            return Err(StoreError::NotFound(format!(
                "finding {finding_id} not found"
            )));
        };
        if duplicate_of_id.is_some() {
            return Err(StoreError::InvalidArgument(format!(
                "cannot set fix-queue decision on duplicate finding {finding_id}"
            )));
        }

        let decision_str = human_decision_str(req.decision);
        let update_res = sqlx::query(
            "UPDATE review_findings
             SET human_decision = $2,
                 fixed_in_revision = CASE WHEN $2 = 'approved' THEN 0 ELSE fixed_in_revision END,
                 updated_at = NOW()
             WHERE id = $1 AND duplicate_of_id IS NULL",
        )
        .bind(finding_id)
        .bind(decision_str)
        .execute(&mut *tx)
        .await?;
        if update_res.rows_affected() == 0 {
            return Err(StoreError::InvalidArgument(format!(
                "cannot set fix-queue decision on duplicate finding {finding_id}"
            )));
        }
        sqlx::query("UPDATE review_audits SET updated_at = NOW() WHERE id = $1")
            .bind(&audit_id)
            .execute(&mut *tx)
            .await?;

        let detail = load_audit_detail_tx(&mut tx, &audit_id).await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Stages all unfixed primary confirmed findings as approved without advancing audit status.
    pub async fn stage_confirmed_findings(
        &self,
        review_id: &str,
        req: &StageConfirmedRequest,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = req.audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        let audit_status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if is_terminal_audit_status(audit_status)
            || audit_status == ReviewAuditStatus::FixesApproved
        {
            return Err(StoreError::Conflict(format!(
                "cannot stage findings for {} audit",
                audit_status_str(audit_status)
            )));
        }

        sqlx::query(
            "UPDATE review_findings
             SET human_decision = $2, updated_at = NOW()
             WHERE audit_id = $1
               AND review_id = $3
               AND duplicate_of_id IS NULL
               AND fixed_in_revision = 0
               AND triage_status = $4",
        )
        .bind(clean_audit)
        .bind(human_decision_str(ReviewFindingHumanDecision::Approved))
        .bind(clean_review)
        .bind(triage_status_str(ReviewFindingTriageStatus::Confirmed))
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE review_audits SET updated_at = NOW() WHERE id = $1")
            .bind(clean_audit)
            .execute(&mut *tx)
            .await?;

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Saves approved and rejected fix decisions and advances the audit.
    pub async fn submit_fix_plan(
        &self,
        review_id: &str,
        req: &SubmitFixPlanRequest,
    ) -> Result<ReviewAuditDetailResponse, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = req.audit_id.trim();
        if clean_review.is_empty() || clean_audit.is_empty() {
            return Err(StoreError::InvalidArgument(
                "review_id and audit_id are required".to_string(),
            ));
        }

        let mut tx = self.pool.begin().await?;
        let audit_status = lock_audit_status(&mut tx, clean_review, clean_audit).await?;
        if is_terminal_audit_status(audit_status)
            || audit_status == ReviewAuditStatus::FixesApproved
        {
            return Err(StoreError::Conflict(format!(
                "cannot submit fix plan for {} audit",
                audit_status_str(audit_status)
            )));
        }

        let approved_ids = if req.use_queued {
            let rows: Vec<(i64,)> = sqlx::query_as(
                "SELECT id FROM review_findings
                 WHERE audit_id = $1 AND review_id = $2
                   AND duplicate_of_id IS NULL
                   AND fixed_in_revision = 0
                   AND human_decision = 'approved'
                 ORDER BY id ASC",
            )
            .bind(clean_audit)
            .bind(clean_review)
            .fetch_all(&mut *tx)
            .await?;
            rows.into_iter().map(|r| r.0).collect::<Vec<_>>()
        } else {
            let mut dedup = BTreeSet::new();
            for &id in &req.approved_finding_ids {
                if id <= 0 {
                    return Err(StoreError::InvalidArgument(
                        "finding IDs must be positive".to_string(),
                    ));
                }
                dedup.insert(id);
            }
            let finding_dups = load_audit_finding_dups(&mut tx, clean_audit).await?;
            for &id in &dedup {
                let Some(dup_of) = finding_dups.get(&id) else {
                    return Err(StoreError::InvalidArgument(format!(
                        "finding {id} does not belong to audit {clean_audit}"
                    )));
                };
                if dup_of.is_some() {
                    return Err(StoreError::InvalidArgument(format!(
                        "cannot approve duplicate finding {id}"
                    )));
                }
            }
            dedup.into_iter().collect::<Vec<_>>()
        };

        if approved_ids.is_empty() {
            sqlx::query(
                "UPDATE review_findings
                 SET human_decision = 'rejected', updated_at = NOW()
                 WHERE audit_id = $1 AND duplicate_of_id IS NULL",
            )
            .bind(clean_audit)
            .execute(&mut *tx)
            .await?;
        } else {
            if !req.use_queued {
                sqlx::query(
                    "UPDATE review_findings
                     SET human_decision = 'approved', fixed_in_revision = 0, updated_at = NOW()
                     WHERE audit_id = $1 AND id = ANY($2) AND duplicate_of_id IS NULL",
                )
                .bind(clean_audit)
                .bind(&approved_ids)
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query(
                "UPDATE review_findings
                 SET human_decision = 'rejected', updated_at = NOW()
                 WHERE audit_id = $1 AND NOT (id = ANY($2)) AND duplicate_of_id IS NULL",
            )
            .bind(clean_audit)
            .bind(&approved_ids)
            .execute(&mut *tx)
            .await?;
        }

        let next_status = if approved_ids.is_empty() {
            ReviewAuditStatus::Completed
        } else {
            ReviewAuditStatus::FixesApproved
        };
        sqlx::query(
            "UPDATE review_audits SET status = $2, error_message = '', updated_at = NOW() WHERE id = $1",
        )
        .bind(clean_audit)
        .bind(audit_status_str(next_status))
        .execute(&mut *tx)
        .await?;

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(detail)
    }

    /// Links fixed findings to a revision and reports whether an audit transitioned to `completed`.
    pub async fn mark_findings_fixed(
        &self,
        req: &MarkFindingsFixedRequest,
    ) -> Result<MarkFindingsFixedResult, StoreError> {
        let clean_review = req.review_id.trim();
        if clean_review.is_empty() || req.finding_ids.is_empty() || req.fixed_in_revision <= 0 {
            return Err(StoreError::InvalidArgument(
                "review_id, finding_ids, and positive fixed_in_revision are required".to_string(),
            ));
        }

        let mut unique_ids = BTreeSet::new();
        for &id in &req.finding_ids {
            if id <= 0 {
                return Err(StoreError::InvalidArgument(
                    "finding_ids must be positive".to_string(),
                ));
            }
            unique_ids.insert(id);
        }
        let ids: Vec<i64> = unique_ids.into_iter().collect();

        let mut tx = self.pool.begin().await?;
        let (rev_exists,): (bool,) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM review_revisions WHERE review_id = $1 AND revision = $2)",
        )
        .bind(clean_review)
        .bind(req.fixed_in_revision)
        .fetch_one(&mut *tx)
        .await?;
        if !rev_exists {
            return Err(StoreError::NotFound(format!(
                "revision {} not found on review {clean_review}",
                req.fixed_in_revision
            )));
        }

        // Lock target audits in sorted ID order before updating findings to avoid deadlocks.
        let audit_rows: Vec<(String,)> = sqlx::query_as(
            "SELECT DISTINCT audit_id
             FROM review_findings
             WHERE review_id = $1 AND id = ANY($2)
             ORDER BY audit_id ASC",
        )
        .bind(clean_review)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
        let audit_ids: Vec<String> = audit_rows.into_iter().map(|r| r.0).collect();
        if audit_ids.is_empty() {
            return Err(StoreError::NotFound(format!(
                "one or more finding_ids were not found on review {clean_review}"
            )));
        }
        let _locked: Vec<(String,)> = sqlx::query_as(
            "SELECT id FROM review_audits WHERE id = ANY($1) ORDER BY id ASC FOR UPDATE",
        )
        .bind(&audit_ids)
        .fetch_all(&mut *tx)
        .await?;

        let update_res = sqlx::query(
            "UPDATE review_findings
             SET fixed_in_revision = $3, updated_at = NOW()
             WHERE review_id = $1 AND id = ANY($2)",
        )
        .bind(clean_review)
        .bind(&ids)
        .bind(req.fixed_in_revision)
        .execute(&mut *tx)
        .await?;
        if update_res.rows_affected() != ids.len() as u64 {
            return Err(StoreError::NotFound(format!(
                "one or more finding_ids were not found on review {clean_review}"
            )));
        }

        let mut completed_audit = false;
        for aid in &audit_ids {
            let (remaining,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*)
                 FROM review_findings
                 WHERE audit_id = $1 AND human_decision = 'approved' AND fixed_in_revision = 0",
            )
            .bind(aid)
            .fetch_one(&mut *tx)
            .await?;
            if remaining == 0 {
                let done = sqlx::query(
                    "UPDATE review_audits
                     SET status = 'completed', error_message = '', updated_at = NOW()
                     WHERE id = $1 AND status = 'fixes_approved'",
                )
                .bind(aid)
                .execute(&mut *tx)
                .await?;
                if done.rows_affected() > 0 {
                    completed_audit = true;
                }
            }
        }

        let last_audit_id = &audit_ids[audit_ids.len() - 1];
        let detail = load_audit_detail_tx(&mut tx, last_audit_id).await?;
        tx.commit().await?;
        Ok(MarkFindingsFixedResult {
            detail,
            completed_audit,
        })
    }
}

async fn load_audit_finding_dups(
    tx: &mut Transaction<'_, Postgres>,
    audit_id: &str,
) -> Result<HashMap<i64, Option<i64>>, StoreError> {
    let rows: Vec<(i64, Option<i64>)> =
        sqlx::query_as("SELECT id, duplicate_of_id FROM review_findings WHERE audit_id = $1")
            .bind(audit_id)
            .fetch_all(&mut **tx)
            .await?;
    Ok(rows.into_iter().collect())
}
