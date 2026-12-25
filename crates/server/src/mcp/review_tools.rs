//! Code review MCP tool handlers.

use krakozhia_protocol::audit::{
    GetReviewFindingsRequest, MarkFindingsFixedRequest, ReviewAuditStatus, TriageFindingsRequest,
};
use krakozhia_protocol::diff::parse_unified_diff_hunks;
use krakozhia_protocol::review::{
    FileChangeType, GetReviewRequest, McpGetReviewResponse, McpReviewFileStats,
    SaveReviewNotesRequest,
};
use krakozhia_store::format_review_url;
use rmcp::ErrorData as McpError;
use rmcp::model::CallToolResult;

use super::{store_tool_error, structured_ok, tool_error};
use crate::events::{AuditPublisher as _, audit_event, audit_status_label};
use crate::http::AppState;
use crate::http::reviews::save_review_notes_and_notify;

pub(super) async fn save_review_notes(
    state: &AppState,
    req: SaveReviewNotesRequest,
) -> Result<CallToolResult, McpError> {
    match save_review_notes_and_notify(state, &req).await {
        Ok(resp) => structured_ok(&resp),
        Err(err) => Ok(tool_error(err.0.message)),
    }
}

pub(super) async fn get_review(
    state: &AppState,
    req: GetReviewRequest,
) -> Result<CallToolResult, McpError> {
    if req.revision < 0 {
        return Ok(tool_error("revision must be non-negative"));
    }
    let rev = (req.revision > 0).then_some(req.revision);
    let detail = match state.store.get_review(&req.review_id, rev, true).await {
        Ok(detail) => detail,
        Err(err) => return Ok(store_tool_error(err)),
    };
    let files = detail
        .files
        .iter()
        .map(|f| {
            let hunks = if f.change_type != FileChangeType::Context && f.omitted_reason.is_empty() {
                parse_unified_diff_hunks(&f.path, &f.unified_diff)
            } else {
                Vec::new()
            };
            McpReviewFileStats {
                id: f.id,
                path: f.path.clone(),
                old_path: f.old_path.clone(),
                change_type: f.change_type,
                language: f.language.clone(),
                added_lines: f.added_lines,
                deleted_lines: f.deleted_lines,
                omitted_reason: f.omitted_reason.clone(),
                hunks,
            }
        })
        .collect();
    structured_ok(&McpGetReviewResponse {
        url: format_review_url(&state.public_url, &detail.review.id),
        review: detail.review,
        revisions: detail.revisions,
        revision: detail.revision,
        files,
    })
}

pub(super) async fn get_review_findings(
    state: &AppState,
    req: GetReviewFindingsRequest,
) -> Result<CallToolResult, McpError> {
    let review_id = req.review_id.trim();
    if review_id.is_empty() {
        return Ok(tool_error("review_id is required"));
    }
    let audit_id = req.audit_id.trim();
    let detail = if !audit_id.is_empty() {
        match state.store.get_audit_detail(review_id, audit_id).await {
            Ok(detail) => detail,
            Err(err) => return Ok(store_tool_error(err)),
        }
    } else {
        if req.revision < 0 {
            return Ok(tool_error("revision must be non-negative"));
        }
        let rev = (req.revision > 0).then_some(req.revision);
        match state.store.get_latest_audit(review_id, rev).await {
            Ok(Some(detail)) => detail,
            Ok(None) => return Ok(tool_error("audit not found")),
            Err(err) => return Ok(store_tool_error(err)),
        }
    };
    structured_ok(&state.decorate_audit_detail(detail))
}

pub(super) async fn triage_review_findings(
    state: &AppState,
    req: TriageFindingsRequest,
) -> Result<CallToolResult, McpError> {
    let detail = match state.store.triage_findings(&req).await {
        Ok(detail) => detail,
        Err(err) => return Ok(store_tool_error(err)),
    };
    state.hub.note_agent_activity(&detail.audit.review_id);
    let detail = state.decorate_audit_detail(detail);
    state
        .publish_audit_event(
            audit_event(
                "audit.updated",
                &detail.audit.review_id,
                detail.audit.revision,
                &detail.audit.id,
                audit_status_label(detail.audit.status),
                0,
            ),
            Some(detail.clone()),
            false,
            &format!("audit rev {} - triaged", detail.audit.revision),
        )
        .await;
    structured_ok(&detail)
}

pub(super) async fn mark_findings_fixed(
    state: &AppState,
    req: MarkFindingsFixedRequest,
) -> Result<CallToolResult, McpError> {
    let result = match state.store.mark_findings_fixed(&req).await {
        Ok(res) => res,
        Err(err) => return Ok(store_tool_error(err)),
    };
    state
        .hub
        .note_agent_activity(&result.detail.audit.review_id);
    let detail = state.decorate_audit_detail(result.detail);
    let activity_text = if detail.audit.status == ReviewAuditStatus::Completed {
        format!("audit rev {} - fixes verified", detail.audit.revision)
    } else {
        String::new()
    };
    state
        .publish_audit_event(
            audit_event(
                "audit.updated",
                &detail.audit.review_id,
                detail.audit.revision,
                &detail.audit.id,
                audit_status_label(detail.audit.status),
                0,
            ),
            Some(detail.clone()),
            false,
            &activity_text,
        )
        .await;
    if result.completed_audit {
        state.hub.clear_audit_progress(&detail.audit.id);
        state
            .cancel_audit_workflows_best_effort(&detail.audit.id)
            .await;
    }
    structured_ok(&detail)
}
