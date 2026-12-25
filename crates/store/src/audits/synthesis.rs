//! Batched `UNNEST` Stage 2 synthesis persistence guarded with `IS DISTINCT FROM`.

use std::collections::{BTreeSet, HashMap, HashSet};

use krakozhia_protocol::audit::{
    ReviewAuditPromptPhase, ReviewAuditRunStatus, ReviewAuditStatus, SynthesizerOutput,
};
use krakozhia_protocol::finding::{ReviewFindingHumanDecision, ReviewFindingTriageStatus};

use super::prompts::insert_prompt_key_tx;
use super::{AuditTransitionResult, list_findings_tx, load_audit_detail_tx, lock_audit_status};
use crate::{Store, StoreError, normalize_node_key, sanitize_audit_error};

impl Store {
    /// Applies sanitized duplicate clusters, node agreement, and auto-dismissals in one transaction.
    pub async fn apply_audit_synthesis(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
        output: &SynthesizerOutput,
        session_id: &str,
        prompt_key: &str,
    ) -> Result<AuditTransitionResult, StoreError> {
        let clean_review = review_id.trim();
        let clean_audit = audit_id.trim();
        let clean_node = normalize_node_key(if node_key.trim().is_empty() {
            "synthesizer"
        } else {
            node_key
        })?;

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
            let err_msg = sanitize_audit_error(&output.failed_message);
            let res = sqlx::query(
                "UPDATE review_audit_runs
                 SET status = $3, stage_message = 'Failed',
                     session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
                     summary_md = CASE WHEN $5 <> '' THEN $5 ELSE summary_md END,
                     error_message = $6,
                     started_at = COALESCE(started_at, NOW()),
                     finished_at = COALESCE(finished_at, NOW()),
                     updated_at = NOW()
                 WHERE audit_id = $1 AND node_key = $2
                   AND (status IS DISTINCT FROM $3 OR error_message IS DISTINCT FROM $6)",
            )
            .bind(clean_audit)
            .bind(&clean_node)
            .bind(ReviewAuditRunStatus::Failed.as_str())
            .bind(session_id.trim())
            .bind(output.summary_md.trim())
            .bind(&err_msg)
            .execute(&mut *tx)
            .await?;
            if !prompt_key.trim().is_empty() {
                insert_prompt_key_tx(
                    &mut tx,
                    clean_audit,
                    &clean_node,
                    ReviewAuditPromptPhase::Synthesizer,
                    prompt_key.trim(),
                )
                .await?;
            }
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

        let mut dup_of: HashMap<i64, i64> = HashMap::new();
        let mut canon_roots = HashSet::new();
        let mut found_by: HashMap<i64, BTreeSet<String>> = HashMap::with_capacity(sorted_ids.len());
        for &id in &sorted_ids {
            let set = found_by.entry(id).or_default();
            if let Some(nk) = finding_node.get(&id).filter(|s| !s.is_empty()) {
                set.insert(nk.clone());
            }
        }

        for cluster in &output.clusters {
            if !finding_node.contains_key(&cluster.canonical_finding_id)
                || kept_duplicate.contains(&cluster.canonical_finding_id)
            {
                continue;
            }
            canon_roots.insert(cluster.canonical_finding_id);
            let entry = found_by.entry(cluster.canonical_finding_id).or_default();
            for node in &cluster.found_by_nodes {
                let clean = node.trim();
                if !clean.is_empty() {
                    entry.insert(clean.to_string());
                }
            }
            for &dup_id in &cluster.duplicate_ids {
                if dup_id == cluster.canonical_finding_id
                    || !finding_node.contains_key(&dup_id)
                    || finding_protected.contains(&dup_id)
                {
                    continue;
                }
                dup_of.entry(dup_id).or_insert(cluster.canonical_finding_id);
                if let Some(dup_node) = finding_node.get(&dup_id).filter(|s| !s.is_empty()) {
                    found_by
                        .entry(cluster.canonical_finding_id)
                        .or_default()
                        .insert(dup_node.clone());
                }
            }
        }

        let mut changed = false;
        let mut prot_ids = Vec::new();
        let mut prot_nodes = Vec::new();
        let mut open_ids = Vec::new();
        let mut open_nodes = Vec::new();
        let mut open_dups = Vec::new();

        for &id in &sorted_ids {
            let nodes: Vec<String> = found_by
                .get(&id)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            let nodes_json = serde_json::to_value(nodes)?;
            if finding_protected.contains(&id) {
                prot_ids.push(id);
                prot_nodes.push(nodes_json);
            } else {
                open_ids.push(id);
                open_nodes.push(nodes_json);
                open_dups.push(dup_of.get(&id).copied());
            }
        }

        if !prot_ids.is_empty() {
            let res = sqlx::query(
                "UPDATE review_findings f
                 SET found_by_nodes = ARRAY(SELECT jsonb_array_elements_text(u.nodes)),
                     updated_at = NOW()
                 FROM UNNEST($2::bigint[], $3::jsonb[]) AS u(id, nodes)
                 WHERE f.id = u.id AND f.audit_id = $1
                   AND f.found_by_nodes IS DISTINCT FROM ARRAY(SELECT jsonb_array_elements_text(u.nodes))",
            )
            .bind(clean_audit)
            .bind(&prot_ids)
            .bind(&prot_nodes)
            .execute(&mut *tx)
            .await?;
            changed |= res.rows_affected() > 0;
        }
        if !open_ids.is_empty() {
            let res = sqlx::query(
                "UPDATE review_findings f
                 SET found_by_nodes = ARRAY(SELECT jsonb_array_elements_text(u.nodes)),
                     duplicate_of_id = u.dup_id,
                     updated_at = NOW()
                 FROM UNNEST($2::bigint[], $3::jsonb[], $4::bigint[]) AS u(id, nodes, dup_id)
                 WHERE f.id = u.id AND f.audit_id = $1
                   AND (
                       f.found_by_nodes IS DISTINCT FROM ARRAY(SELECT jsonb_array_elements_text(u.nodes))
                       OR f.duplicate_of_id IS DISTINCT FROM u.dup_id
                   )",
            )
            .bind(clean_audit)
            .bind(&open_ids)
            .bind(&open_nodes)
            .bind(&open_dups)
            .execute(&mut *tx)
            .await?;
            changed |= res.rows_affected() > 0;
        }

        let mut dis_ids = Vec::new();
        let mut dis_reasons = Vec::new();
        for dismissal in &output.dismissals {
            if !finding_node.contains_key(&dismissal.finding_id)
                || canon_roots.contains(&dismissal.finding_id)
                || finding_decision.get(&dismissal.finding_id)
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
            dis_ids.push(dismissal.finding_id);
            dis_reasons.push(reason);
        }
        if !dis_ids.is_empty() {
            let res = sqlx::query(
                "UPDATE review_findings f
                 SET triage_status = CASE WHEN f.triage_status = 'pending' THEN 'dismissed' ELSE f.triage_status END,
                     main_agent_note = CASE WHEN f.main_agent_note = '' THEN u.reason ELSE f.main_agent_note END,
                     updated_at = NOW()
                 FROM UNNEST($2::bigint[], $3::text[]) AS u(id, reason)
                 WHERE f.id = u.id AND f.audit_id = $1
                   AND (f.triage_status = 'pending' OR f.main_agent_note = '')",
            )
            .bind(clean_audit)
            .bind(&dis_ids)
            .bind(&dis_reasons)
            .execute(&mut *tx)
            .await?;
            changed |= res.rows_affected() > 0;
        }

        let run_res = sqlx::query(
            "UPDATE review_audit_runs
             SET status = $3, stage_message = 'Completed',
                 session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
                 summary_md = CASE WHEN $5 <> '' THEN $5 ELSE summary_md END,
                 error_message = '',
                 started_at = COALESCE(started_at, NOW()),
                 finished_at = COALESCE(finished_at, NOW()),
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2
               AND (
                   status IS DISTINCT FROM $3
                   OR ($4 <> '' AND session_id IS DISTINCT FROM $4)
                   OR ($5 <> '' AND summary_md IS DISTINCT FROM $5)
                   OR error_message <> ''
               )",
        )
        .bind(clean_audit)
        .bind(&clean_node)
        .bind(ReviewAuditRunStatus::Completed.as_str())
        .bind(session_id.trim())
        .bind(output.summary_md.trim())
        .execute(&mut *tx)
        .await?;
        changed |= run_res.rows_affected() > 0;

        if !prompt_key.trim().is_empty() {
            insert_prompt_key_tx(
                &mut tx,
                clean_audit,
                &clean_node,
                ReviewAuditPromptPhase::Synthesizer,
                prompt_key.trim(),
            )
            .await?;
        }

        let detail = load_audit_detail_tx(&mut tx, clean_audit).await?;
        tx.commit().await?;
        Ok(AuditTransitionResult { detail, changed })
    }

    /// Marks the synthesizer node skipped with a reason idempotently.
    pub async fn skip_audit_synthesizer(
        &self,
        review_id: &str,
        audit_id: &str,
        node_key: &str,
        skip_reason: &str,
    ) -> Result<AuditTransitionResult, StoreError> {
        let clean_node = normalize_node_key(node_key)?;
        let clean_reason = sanitize_audit_error(skip_reason);
        let mut tx = self.pool.begin().await?;
        let audit_status = lock_audit_status(&mut tx, review_id.trim(), audit_id.trim()).await?;
        if audit_status == ReviewAuditStatus::Cancelled {
            let detail = load_audit_detail_tx(&mut tx, audit_id.trim()).await?;
            tx.commit().await?;
            return Ok(AuditTransitionResult {
                detail,
                changed: false,
            });
        }
        let res = sqlx::query(
            "UPDATE review_audit_runs
             SET status = $3, stage_message = 'Skipped',
                 skip_reason = $4, error_message = '',
                 finished_at = COALESCE(finished_at, NOW()),
                 updated_at = NOW()
             WHERE audit_id = $1 AND node_key = $2
               AND (
                   status IS DISTINCT FROM $3
                   OR skip_reason IS DISTINCT FROM $4
                   OR error_message <> ''
               )",
        )
        .bind(audit_id.trim())
        .bind(&clean_node)
        .bind(ReviewAuditRunStatus::Skipped.as_str())
        .bind(&clean_reason)
        .execute(&mut *tx)
        .await?;

        let detail = load_audit_detail_tx(&mut tx, audit_id.trim()).await?;
        if res.rows_affected() == 0 && !detail.runs.iter().any(|r| r.node_key == clean_node) {
            return Err(StoreError::NotFound(format!(
                "run \"{clean_node}\" not found on audit \"{}\"",
                audit_id.trim()
            )));
        }
        tx.commit().await?;
        Ok(AuditTransitionResult {
            detail,
            changed: res.rows_affected() > 0,
        })
    }
}
