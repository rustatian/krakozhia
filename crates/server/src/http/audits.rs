//! HTTP handlers for multi-agent audits, live progress heartbeats, retries, and fix plans.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use krakozhia_artifacts::ArtifactKey;
use krakozhia_protocol::audit::{
    AuditPromptRecord, RetryAuditNodeRequest, ReviewAudit, ReviewAuditDetailResponse,
    ReviewAuditMode, ReviewAuditStatus, ReviewerScope, RunProgressUpdate,
    SetFindingDecisionRequest, StageConfirmedRequest, StartAuditRequest, SubmitFixPlanRequest,
};
use krakozhia_protocol::error::{ApiError, validate_review_id};
use krakozhia_protocol::temporal::PromptArchive;
use krakozhia_review_graph::{RetryNodeTarget, build_retry_node_spec, initial_graph};
use serde::Deserialize;

use super::{AppState, HttpError};
use crate::events::{AuditPublisher as _, audit_event, audit_status_label};
use crate::workflows::audit::ReviewAuditWorkflowInput;
use crate::workflows::client::WorkflowError;
use crate::workflows::retry::RetryAuditNodeWorkflowInput;

/// Request body for `POST /api/v1/audits/{audit_id}/cancel`.
#[derive(Debug, Default, Deserialize)]
pub struct CancelAuditRequest {
    /// Optional cancellation reason stored on the audit.
    #[serde(default)]
    pub reason: String,
}

/// Handles `GET /api/v1/reviews/{id}/audits`.
pub async fn handle_list_audits(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<ReviewAudit>>, HttpError> {
    validate_review_id(&id)?;
    let audits = state.store.list_audits(&id).await?;
    Ok(Json(audits))
}

/// Handles `POST /api/v1/reviews/{id}/audits`.
pub async fn handle_start_audit(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<StartAuditRequest>,
) -> Result<(StatusCode, Json<ReviewAuditDetailResponse>), HttpError> {
    validate_review_id(&id)?;
    let detail = start_audit_internal(&state, &id, &req, false)
        .await?
        .ok_or_else(|| ApiError::conflict("audit already exists for this revision"))?;
    Ok((StatusCode::CREATED, Json(detail)))
}

/// Spawns a detached automatic audit after `save_review_notes` promotes a revision to ready.
pub(crate) fn spawn_auto_audit(state: AppState, review_id: String, revision: i32) {
    tokio::spawn(async move {
        let req = if revision <= 1 {
            StartAuditRequest {
                revision: 1,
                mode: ReviewAuditMode::Full,
                ..Default::default()
            }
        } else {
            let base_rev = match state
                .store
                .get_latest_audited_revision_before(&review_id, revision)
                .await
            {
                Ok(Some(base)) => base,
                Ok(None) => return,
                Err(err) => {
                    tracing::warn!(review_id, revision, error = %err, "failed to look up prior audited revision");
                    return;
                }
            };
            StartAuditRequest {
                revision,
                mode: ReviewAuditMode::Delta,
                base_revision: base_rev,
                ..Default::default()
            }
        };
        if let Err(err) = start_audit_internal(&state, &review_id, &req, true).await {
            tracing::warn!(review_id, revision, error = %err.0, "auto-start review audit failed");
        }
    });
}

async fn start_audit_internal(
    state: &AppState,
    review_id: &str,
    req: &StartAuditRequest,
    only_if_first: bool,
) -> Result<Option<ReviewAuditDetailResponse>, HttpError> {
    let Some(launcher) = &state.launcher else {
        return Err(ApiError::internal("temporal audit workflow is not configured").into());
    };
    let scope = ReviewerScope::from_reviewers(&req.reviewers)?;
    let init = initial_graph(scope);

    let created = state
        .store
        .create_audit(
            review_id,
            req,
            scope,
            &init.runs,
            &init.edges,
            only_if_first,
        )
        .await?;
    if !created.created {
        return Ok(None);
    }
    let Some(mut detail) = created.detail else {
        return Ok(None);
    };
    state
        .hub
        .cache_audit_review_id(&detail.audit.id, &detail.audit.review_id);

    let node_sessions: BTreeMap<String, String> = created.prior_sessions.into_iter().collect();
    let wf_input = ReviewAuditWorkflowInput {
        audit_id: detail.audit.id.clone(),
        review_id: detail.audit.review_id.clone(),
        revision: detail.audit.revision,
        mode: detail.audit.mode,
        base_revision: detail.audit.base_revision,
        reviewer_scope: scope,
        node_sessions,
    };

    let started = match launcher.start_review_audit(wf_input).await {
        Ok(started) => started,
        Err(err) => {
            let reason = format!("failed to start workflow: {err}");
            if let Ok(cancelled) = state
                .store
                .cancel_audit_in_db(&detail.audit.review_id, &detail.audit.id, &reason)
                .await
            {
                state.hub.clear_audit_progress(&cancelled.audit.id);
                state
                    .publish_audit_event(
                        audit_event(
                            "audit.updated",
                            &cancelled.audit.review_id,
                            cancelled.audit.revision,
                            &cancelled.audit.id,
                            audit_status_label(cancelled.audit.status),
                            0,
                        ),
                        Some(cancelled),
                        false,
                        "",
                    )
                    .await;
            }
            return Err(map_workflow_error(err));
        }
    };

    let run_id = started.run_id.unwrap_or_default();
    if let Err(err) = state
        .store
        .set_audit_workflow_run(&detail.audit.id, &run_id)
        .await
    {
        tracing::warn!(audit_id = %detail.audit.id, error = %err, "failed to store temporal workflow run id");
    } else {
        detail.audit.workflow_run_id = run_id;
    }

    if !only_if_first {
        state
            .cancel_active_audits(
                review_id,
                None,
                Some(&detail.audit.id),
                "superseded by new audit run",
            )
            .await;
    }

    let detail = state.decorate_audit_detail(detail);
    let mode_label = detail.audit.mode.as_str();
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
            &format!("audit rev {} - {mode_label}", detail.audit.revision),
        )
        .await;
    Ok(Some(detail))
}

/// Handles `GET /api/v1/audits/{audit_id}`.
pub async fn handle_get_audit(
    State(state): State<AppState>,
    Path(audit_id): Path<String>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    let review_id = state.store.get_audit_review_id(&audit_id).await?;
    state.hub.cache_audit_review_id(&audit_id, &review_id);
    let detail = state.store.get_audit_detail(&review_id, &audit_id).await?;
    Ok(Json(state.decorate_audit_detail(detail)))
}

/// Handles `POST /api/v1/audits/{audit_id}/cancel`.
pub async fn handle_cancel_audit(
    State(state): State<AppState>,
    Path(audit_id): Path<String>,
    body: Option<Json<CancelAuditRequest>>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    let review_id = state.store.get_audit_review_id(&audit_id).await?;
    let reason = body
        .map(|Json(req)| req.reason.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "cancelled by user".to_string());
    let detail = state
        .store
        .cancel_audit_in_db(&review_id, &audit_id, &reason)
        .await?;
    state.hub.clear_audit_progress(&audit_id);
    state.cancel_audit_workflows_best_effort(&audit_id).await;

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
            &format!("audit rev {} - cancelled", detail.audit.revision),
        )
        .await;
    Ok(Json(detail))
}

/// Handles `GET /api/v1/audits/{audit_id}/prompts` by hydrating archives from RustFS.
pub async fn handle_get_audit_prompts(
    State(state): State<AppState>,
    Path(audit_id): Path<String>,
) -> Result<Json<Vec<AuditPromptRecord>>, HttpError> {
    let _review_id = state.store.get_audit_review_id(&audit_id).await?;
    let rows = state.store.get_audit_prompts(&audit_id, None).await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let Ok(key) = ArtifactKey::parse(&row.artifact_key) else {
            tracing::warn!(
                audit_id,
                prompt_id = row.id,
                "skipping invalid prompt artifact key"
            );
            continue;
        };
        let archive = match state.artifacts.get_json_zst::<PromptArchive>(&key).await {
            Ok(archive) => archive,
            Err(err) if err.is_not_found() => {
                tracing::warn!(audit_id, key = %key, "prompt archive missing in RustFS; skipping");
                continue;
            }
            Err(err) => {
                return Err(ApiError::internal(format!("load prompt archive: {err}")).into());
            }
        };
        out.push(AuditPromptRecord {
            id: row.id,
            audit_id: row.audit_id,
            node_key: row.node_key,
            attempt: row.attempt,
            phase: row.phase,
            prompt_md: archive.prompt_md,
            injected_context: archive.injected_context,
            created_at: row.created_at,
        });
    }
    Ok(Json(out))
}

/// Handles `POST /api/v1/audits/{audit_id}/runs/{node_key}/progress` without DB writes.
pub async fn handle_run_progress(
    State(state): State<AppState>,
    Path((audit_id, node_key)): Path<(String, String)>,
    Json(update): Json<RunProgressUpdate>,
) -> Result<StatusCode, HttpError> {
    let clean_audit = audit_id.trim();
    let clean_node = node_key.trim();
    if clean_audit.is_empty() || clean_node.is_empty() {
        return Err(ApiError::invalid_argument("audit_id and node_key are required").into());
    }
    let review_id = match state.hub.cached_audit_review_id(clean_audit) {
        Some(cached) => cached,
        None => {
            let fetched = state.store.get_audit_review_id(clean_audit).await?;
            state.hub.cache_audit_review_id(clean_audit, &fetched);
            fetched
        }
    };
    state.hub.record_progress(clean_audit, clean_node, &update);
    state
        .publish_audit_event(
            audit_event("audit.updated", &review_id, 0, clean_audit, "running", 0),
            None,
            true,
            "",
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

/// Handles `POST /api/v1/audits/{audit_id}/runs/{node_key}/retry`.
pub async fn handle_retry_audit_node(
    State(state): State<AppState>,
    Path((audit_id, node_key)): Path<(String, String)>,
    body: Option<Json<RetryAuditNodeRequest>>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    let Some(launcher) = &state.launcher else {
        return Err(ApiError::internal("temporal audit workflow is not configured").into());
    };
    let effective_key = body
        .as_ref()
        .map(|Json(req)| req.node_key.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(node_key.trim())
        .to_string();
    let review_id = state.store.get_audit_review_id(&audit_id).await?;
    let current = state.store.get_audit_detail(&review_id, &audit_id).await?;
    let scope = current.audit.reviewer_scope;
    let target = build_retry_node_spec(scope, &effective_key, &current.runs)
        .map_err(ApiError::invalid_argument)?;

    let reset = state
        .store
        .reset_audit_run_for_retry(&review_id, &audit_id, &effective_key)
        .await?;
    let (node_spec, prior_session_id) = match target {
        RetryNodeTarget::Reviewer {
            spec,
            prior_session_id,
        } => (Some(*spec), prior_session_id),
        RetryNodeTarget::Synthesizer => (None, String::new()),
    };

    let input = RetryAuditNodeWorkflowInput {
        audit_id: reset.detail.audit.id.clone(),
        review_id: reset.detail.audit.review_id.clone(),
        revision: reset.detail.audit.revision,
        mode: reset.detail.audit.mode,
        base_revision: reset.detail.audit.base_revision,
        reviewer_scope: scope,
        node_spec,
        prior_session_id,
    };

    if let Err(err) = launcher.start_retry_node(input).await {
        if let Err(rev_err) = state
            .store
            .revert_audit_run_retry(
                &review_id,
                &audit_id,
                &effective_key,
                &reset.previous_audit_status,
                &reset.previous_run_error,
            )
            .await
        {
            tracing::warn!(audit_id, node_key = %effective_key, error = %rev_err, "failed to revert node retry after launcher error");
        }
        return Err(map_workflow_error(err));
    }

    let detail = state.decorate_audit_detail(reset.detail);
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
            "",
        )
        .await;
    Ok(Json(detail))
}

/// Handles `PATCH /api/v1/findings/{finding_id}/decision`.
pub async fn handle_set_finding_decision(
    State(state): State<AppState>,
    Path(finding_id): Path<i64>,
    Json(req): Json<SetFindingDecisionRequest>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    let detail = state.store.set_finding_decision(finding_id, &req).await?;
    let detail = state.decorate_audit_detail(detail);
    state
        .publish_audit_event(
            audit_event(
                "audit.updated",
                &detail.audit.review_id,
                detail.audit.revision,
                &detail.audit.id,
                audit_status_label(detail.audit.status),
                finding_id,
            ),
            Some(detail.clone()),
            false,
            "",
        )
        .await;
    Ok(Json(detail))
}

/// Handles `POST /api/v1/reviews/{id}/findings/stage`.
pub async fn handle_stage_confirmed_findings(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<StageConfirmedRequest>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    validate_review_id(&id)?;
    let detail = state.store.stage_confirmed_findings(&id, &req).await?;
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
            "",
        )
        .await;
    Ok(Json(detail))
}

/// Handles `POST /api/v1/reviews/{id}/fix-plan`.
pub async fn handle_submit_fix_plan(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SubmitFixPlanRequest>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    validate_review_id(&id)?;
    let detail = state.store.submit_fix_plan(&id, &req).await?;
    let detail = state.decorate_audit_detail(detail);
    let activity_text = match detail.audit.status {
        ReviewAuditStatus::FixesApproved | ReviewAuditStatus::Completed => format!(
            "audit rev {} - {}",
            detail.audit.revision,
            audit_status_label(detail.audit.status)
        ),
        _ => String::new(),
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
    match detail.audit.status {
        ReviewAuditStatus::FixesApproved => {
            state
                .publish_audit_event(
                    audit_event(
                        "findings.fix_approved",
                        &detail.audit.review_id,
                        detail.audit.revision,
                        &detail.audit.id,
                        audit_status_label(detail.audit.status),
                        0,
                    ),
                    Some(detail.clone()),
                    true,
                    "",
                )
                .await;
        }
        ReviewAuditStatus::Completed => {
            state.hub.clear_audit_progress(&detail.audit.id);
            state
                .cancel_audit_workflows_best_effort(&detail.audit.id)
                .await;
        }
        _ => {}
    }
    Ok(Json(detail))
}

fn map_workflow_error(err: WorkflowError) -> HttpError {
    match err {
        WorkflowError::AlreadyRunning => ApiError::conflict("workflow is already running").into(),
        WorkflowError::NotFound => ApiError::not_found("workflow not found").into(),
        WorkflowError::Other(msg) => ApiError::internal(msg).into(),
    }
}
