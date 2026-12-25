//! PostgreSQL row decoders for audits, runs, findings, and prompt records.

use krakozhia_protocol::audit::{
    ReviewAudit, ReviewAuditGraphEdge, ReviewAuditMode, ReviewAuditNodeKind,
    ReviewAuditPromptPhase, ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus, ReviewerScope,
};
use krakozhia_protocol::finding::{
    ReviewFinding, ReviewFindingCategory, ReviewFindingHumanDecision, ReviewFindingLikelihood,
    ReviewFindingReference, ReviewFindingSeverity, ReviewFindingSide, ReviewFindingTriageStatus,
};
use sqlx::Row;
use sqlx::postgres::PgRow;

use super::prompts::StoredPromptRecord;
use crate::{StoreError, parse_enum};

pub(crate) fn decode_audit_row(row: &PgRow) -> Result<ReviewAudit, StoreError> {
    let mode_raw: String = row.try_get("mode")?;
    let scope_raw: String = row.try_get("reviewer_scope")?;
    let status_raw: String = row.try_get("status")?;
    let edges_val: serde_json::Value = row.try_get("graph_edges_json")?;
    let graph_edges: Vec<ReviewAuditGraphEdge> = serde_json::from_value(edges_val)?;
    Ok(ReviewAudit {
        id: row.try_get("id")?,
        review_id: row.try_get("review_id")?,
        revision: row.try_get("revision")?,
        mode: parse_enum::<ReviewAuditMode>(&mode_raw)?,
        reviewer_scope: parse_enum::<ReviewerScope>(&scope_raw)?,
        base_revision: row.try_get("base_revision")?,
        workflow_id: row.try_get("workflow_id")?,
        workflow_run_id: row.try_get("workflow_run_id")?,
        status: parse_enum::<ReviewAuditStatus>(&status_raw)?,
        triage_summary_md: row.try_get("triage_summary_md")?,
        error_message: row.try_get("error_message")?,
        graph_edges,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

pub(crate) fn decode_audit_run_row(row: &PgRow) -> Result<ReviewAuditRun, StoreError> {
    let kind_raw: String = row.try_get("node_kind")?;
    let status_raw: String = row.try_get("status")?;
    Ok(ReviewAuditRun {
        id: row.try_get("id")?,
        audit_id: row.try_get("audit_id")?,
        reviewer: row.try_get("reviewer")?,
        node_key: row.try_get("node_key")?,
        node_kind: parse_enum::<ReviewAuditNodeKind>(&kind_raw)?,
        label: row.try_get("label")?,
        model: row.try_get("model")?,
        reasoning_effort: row.try_get("reasoning_effort")?,
        focus_md: row.try_get("focus_md")?,
        target_bundles: row.try_get("target_bundles")?,
        assigned_skills: row.try_get("assigned_skills")?,
        raw_finding_count: row.try_get("raw_finding_count")?,
        skip_reason: row.try_get("skip_reason")?,
        status: parse_enum::<ReviewAuditRunStatus>(&status_raw)?,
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

pub(crate) fn decode_finding_row(row: &PgRow) -> Result<ReviewFinding, StoreError> {
    let severity_raw: String = row.try_get("severity")?;
    let likelihood_raw: String = row.try_get("likelihood")?;
    let category_raw: String = row.try_get("category")?;
    let side_raw: String = row.try_get("side")?;
    let triage_raw: String = row.try_get("triage_status")?;
    let decision_raw: String = row.try_get("human_decision")?;
    let refs_val: serde_json::Value = row.try_get("references_json")?;
    let references: Vec<ReviewFindingReference> = serde_json::from_value(refs_val)?;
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
        severity: parse_enum::<ReviewFindingSeverity>(&severity_raw)?,
        likelihood: parse_enum::<ReviewFindingLikelihood>(&likelihood_raw)?,
        category: parse_enum::<ReviewFindingCategory>(&category_raw)?,
        file_path: row.try_get("file_path")?,
        side: parse_enum::<ReviewFindingSide>(&side_raw)?,
        start_line: row.try_get("start_line")?,
        end_line: row.try_get("end_line")?,
        code_snippet: row.try_get("code_snippet")?,
        title: row.try_get("title")?,
        body_md: row.try_get("body_md")?,
        trigger_md: row.try_get("trigger_md")?,
        suggested_fix_md: row.try_get("suggested_fix_md")?,
        references,
        triage_status: parse_enum::<ReviewFindingTriageStatus>(&triage_raw)?,
        main_agent_note: row.try_get("main_agent_note")?,
        human_decision: parse_enum::<ReviewFindingHumanDecision>(&decision_raw)?,
        fixed_in_revision: row.try_get("fixed_in_revision")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

pub(crate) fn decode_prompt_record_row(row: &PgRow) -> Result<StoredPromptRecord, StoreError> {
    let phase_raw: String = row.try_get("phase")?;
    Ok(StoredPromptRecord {
        id: row.try_get("id")?,
        audit_id: row.try_get("audit_id")?,
        node_key: row.try_get("node_key")?,
        attempt: row.try_get("attempt")?,
        phase: parse_enum::<ReviewAuditPromptPhase>(&phase_raw)?,
        artifact_key: row.try_get("artifact_key")?,
        created_at: row.try_get("created_at")?,
    })
}
