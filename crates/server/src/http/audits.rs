//! HTTP handlers for multi-agent audits, node runs, retries, prompts, and finding triage.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use krakozhia_api::error::{ApiError, validate_review_id};
use krakozhia_api::events::ReviewEvent;
use krakozhia_api::types::{
    AuditContextResponse, AuditPromptRecord, CompleteAuditRunRequest, FailAuditRunRequest,
    FinalizeAuditRequest, InjectedContextItem, RetryAuditNodeRequest, ReviewAudit,
    ReviewAuditDetailResponse, ReviewAuditMode, ReviewAuditNodeKind, ReviewAuditPromptPhase,
    ReviewAuditRun, ReviewAuditRunStatus, ReviewAuditStatus, SetFindingDecisionRequest,
    StageConfirmedRequest, StartAuditRequest, SubmitFixPlanRequest, UpdateAuditRunStatusRequest,
};
use serde::{Deserialize, Serialize};

use super::{AppState, HttpError, audit_status_label};
use crate::reviewwf::client::WorkflowError;
use crate::reviewwf::graph::{
    EFFORT_HIGH, EFFORT_MEDIUM, EFFORT_ULTRA, MODEL_CODEX_ASTRA, MODEL_GEMINI_HELIUM_MEDIUM,
    MODEL_GEMINI_NEON_HIGH, NODE_KEY_AGY_GENERAL, NODE_KEY_CODEX_FULL, NODE_KEY_GATE,
    NODE_KEY_PLANNER, NODE_KEY_SYNTHESIZER, NodeSpec, REVIEWER_AGY, REVIEWER_CODEX,
    agy_general_node_spec, build_graph_edges, codex_full_node_spec, lookup_specialist_lens,
};
use crate::reviewwf::workflows::{RetryAuditNodeWorkflowInput, ReviewAuditWorkflowInput};
use crate::store::audits::AuditRunSeed;
use crate::store::format_review_url;

/// Request body for `POST /api/v1/audits/{audit_id}/cancel`.
#[derive(Debug, Default, Deserialize)]
pub struct CancelAuditRequest {
    /// Optional cancellation reason stored on the audit.
    #[serde(default)]
    pub reason: String,
}

/// Request body for `POST /api/v1/audits/{audit_id}/prompts`.
#[derive(Debug, Deserialize)]
pub struct RecordAuditPromptRequest {
    /// Graph node key.
    pub node_key: String,
    /// Prompt phase (`pass1`, `planner`, or `synthesizer`).
    #[serde(default)]
    pub phase: ReviewAuditPromptPhase,
    /// Rendered prompt Markdown.
    pub prompt_md: String,
    /// Optional injected context snapshot items.
    #[serde(default)]
    pub injected_context: Vec<InjectedContextItem>,
}

/// Response body for `POST /api/v1/audits/{audit_id}/prompts`.
#[derive(Debug, Serialize)]
pub struct RecordAuditPromptResponse {
    /// Inserted prompt history row identifier.
    pub id: i64,
    /// 1-based attempt number for this `(audit_id, node_key, phase)`.
    pub attempt: i32,
}

struct ReviewerSelection {
    include_codex: bool,
    include_agy: bool,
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
    let selection = parse_reviewer_selection(&req.reviewers)?;
    let initial_runs = build_initial_run_seeds(&selection);
    let initial_edges = build_graph_edges(
        false,
        selection.include_codex,
        selection.include_agy,
        &[],
        &[],
    );

    let created = state
        .store
        .create_audit(review_id, req, &initial_runs, &initial_edges, only_if_first)
        .await?;
    if !created.created {
        return Ok(None);
    }
    let Some(mut detail) = created.detail else {
        return Ok(None);
    };

    let mut reviewers = Vec::new();
    if selection.include_agy {
        reviewers.push(REVIEWER_AGY.to_string());
    }
    if selection.include_codex {
        reviewers.push(REVIEWER_CODEX.to_string());
    }
    let node_sessions: BTreeMap<String, String> = created.prior_sessions.into_iter().collect();

    let wf_input = ReviewAuditWorkflowInput {
        audit_id: detail.audit.id.clone(),
        review_id: detail.audit.review_id.clone(),
        revision: detail.audit.revision,
        mode: detail.audit.mode,
        base_revision: detail.audit.base_revision,
        reviewers,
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
        .set_audit_workflow_run(&detail.audit.id, &started.workflow_id, &run_id)
        .await
    {
        tracing::warn!(audit_id = %detail.audit.id, error = %err, "failed to store temporal workflow run id");
    } else {
        detail.audit.workflow_id = started.workflow_id;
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

    let detail = state.attach_workflow_url(detail);
    let mode_label = match detail.audit.mode {
        ReviewAuditMode::Full => "full",
        ReviewAuditMode::Delta => "delta",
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
    let detail = state.store.get_audit_detail(&review_id, &audit_id).await?;
    Ok(Json(state.attach_workflow_url(detail)))
}

/// Handles `GET /api/v1/audits/{audit_id}/context`.
pub async fn handle_get_audit_context(
    State(state): State<AppState>,
    Path(audit_id): Path<String>,
) -> Result<Json<AuditContextResponse>, HttpError> {
    let mut ctx = state.store.get_audit_context(&audit_id).await?;
    ctx.review_detail.url = format_review_url(&state.public_url, &ctx.review_detail.review.id);
    ctx.review_detail.temporal_ui_url = state.temporal_ui_url.clone();
    ctx.review_detail.agent_online = state.hub.is_agent_online(&ctx.review_detail.review.id);
    if let Some(audit) = ctx.review_detail.latest_audit.take() {
        let audit = state.attach_workflow_url(audit);
        ctx.review_detail.audit_workflow_url = audit.workflow_url.clone();
        ctx.review_detail.latest_audit = Some(audit);
    }
    if let Some(base) = ctx.base_detail.as_mut() {
        base.url = format_review_url(&state.public_url, &base.review.id);
        base.temporal_ui_url = state.temporal_ui_url.clone();
    }
    if let Some(prior) = ctx.prior_audit.take() {
        ctx.prior_audit = Some(state.attach_workflow_url(prior));
    }
    Ok(Json(ctx))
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
    state.cancel_audit_workflows_best_effort(&audit_id).await;

    let detail = state.attach_workflow_url(detail);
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

/// Handles `GET /api/v1/audits/{audit_id}/prompts`.
pub async fn handle_get_audit_prompts(
    State(state): State<AppState>,
    Path(audit_id): Path<String>,
) -> Result<Json<Vec<AuditPromptRecord>>, HttpError> {
    let review_id = state.store.get_audit_review_id(&audit_id).await?;
    let prompts = state.store.get_audit_prompts(&review_id, &audit_id).await?;
    Ok(Json(prompts))
}

/// Handles `POST /api/v1/audits/{audit_id}/prompts`.
pub async fn handle_record_audit_prompt(
    State(state): State<AppState>,
    Path(audit_id): Path<String>,
    Json(req): Json<RecordAuditPromptRequest>,
) -> Result<(StatusCode, Json<RecordAuditPromptResponse>), HttpError> {
    let review_id = state.store.get_audit_review_id(&audit_id).await?;
    let recorded = state
        .store
        .record_audit_prompt(
            &review_id,
            &audit_id,
            &req.node_key,
            req.phase,
            &req.prompt_md,
            &req.injected_context,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(RecordAuditPromptResponse {
            id: recorded.id,
            attempt: recorded.attempt,
        }),
    ))
}

/// Handles `PATCH /api/v1/audits/{audit_id}/runs/{node_key}`.
pub async fn handle_update_audit_run(
    State(state): State<AppState>,
    Path((audit_id, node_key)): Path<(String, String)>,
    Json(req): Json<UpdateAuditRunStatusRequest>,
) -> Result<Json<ReviewAuditRun>, HttpError> {
    let review_id = state.store.get_audit_review_id(&audit_id).await?;
    let run = state
        .store
        .update_audit_run_status(&review_id, &audit_id, &node_key, &req)
        .await?;
    state
        .publish_audit_event(
            audit_event(
                "audit.updated",
                &review_id,
                0,
                &audit_id,
                run_status_label(run.status),
                0,
            ),
            None,
            false,
            "",
        )
        .await;
    Ok(Json(run))
}

/// Handles `POST /api/v1/audits/{audit_id}/runs/{node_key}/complete`.
pub async fn handle_complete_audit_run(
    State(state): State<AppState>,
    Path((audit_id, node_key)): Path<(String, String)>,
    Json(req): Json<CompleteAuditRunRequest>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    let review_id = state.store.get_audit_review_id(&audit_id).await?;
    let detail = state
        .store
        .complete_audit_run(&review_id, &audit_id, &node_key, &req)
        .await?;

    let detail = state.attach_workflow_url(detail);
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

/// Handles `POST /api/v1/audits/{audit_id}/runs/{node_key}/fail`.
pub async fn handle_fail_audit_run(
    State(state): State<AppState>,
    Path((audit_id, node_key)): Path<(String, String)>,
    Json(req): Json<FailAuditRunRequest>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    let review_id = state.store.get_audit_review_id(&audit_id).await?;
    let detail = state
        .store
        .fail_audit_run(&review_id, &audit_id, &node_key, &req)
        .await?;

    let detail = state.attach_workflow_url(detail);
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
            &format!("audit rev {} - {node_key} failed", detail.audit.revision),
        )
        .await;
    Ok(Json(detail))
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
    let reset = state
        .store
        .reset_audit_run_for_retry(&review_id, &audit_id, &effective_key)
        .await?;

    let node_spec = build_retry_node_spec(&reset.detail, &effective_key);
    let prior_session_id = reset
        .detail
        .runs
        .iter()
        .find(|r| r.node_key == effective_key)
        .map(|r| r.session_id.clone())
        .unwrap_or_default();
    let include_agy = reset
        .detail
        .runs
        .iter()
        .any(|r| r.node_key == NODE_KEY_SYNTHESIZER || r.reviewer == REVIEWER_AGY);

    let input = RetryAuditNodeWorkflowInput {
        audit_id: reset.detail.audit.id.clone(),
        review_id: reset.detail.audit.review_id.clone(),
        revision: reset.detail.audit.revision,
        mode: reset.detail.audit.mode,
        base_revision: reset.detail.audit.base_revision,
        node_spec,
        prior_session_id,
        include_agy,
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

    let detail = state.attach_workflow_url(reset.detail);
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

/// Handles `POST /api/v1/audits/{audit_id}/finalize`.
pub async fn handle_finalize_audit(
    State(state): State<AppState>,
    Path(audit_id): Path<String>,
    Json(req): Json<FinalizeAuditRequest>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    let review_id = state.store.get_audit_review_id(&audit_id).await?;
    let detail = state
        .store
        .finalize_audit(&review_id, &audit_id, &req)
        .await?;

    let detail = state.attach_workflow_url(detail);
    let activity_text = match detail.audit.status {
        ReviewAuditStatus::AwaitingTriage
        | ReviewAuditStatus::Completed
        | ReviewAuditStatus::Failed => format!(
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
    if detail.audit.status == ReviewAuditStatus::AwaitingTriage {
        state
            .publish_audit_event(
                audit_event(
                    "agent_review.ready_for_triage",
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
    Ok(Json(detail))
}

/// Handles `PATCH /api/v1/findings/{finding_id}/decision`.
pub async fn handle_set_finding_decision(
    State(state): State<AppState>,
    Path(finding_id): Path<i64>,
    Json(req): Json<SetFindingDecisionRequest>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    let detail = state.store.set_finding_decision(finding_id, &req).await?;

    let detail = state.attach_workflow_url(detail);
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

    let detail = state.attach_workflow_url(detail);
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

    let detail = state.attach_workflow_url(detail);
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
            state
                .cancel_audit_workflows_best_effort(&detail.audit.id)
                .await;
        }
        _ => {}
    }
    Ok(Json(detail))
}

pub(crate) fn audit_event(
    event: &str,
    review_id: &str,
    revision: i32,
    audit_id: &str,
    audit_status: &str,
    finding_id: i64,
) -> ReviewEvent {
    ReviewEvent {
        event: event.to_string(),
        review_id: review_id.to_string(),
        revision,
        status: String::new(),
        audit_id: audit_id.to_string(),
        audit_status: audit_status.to_string(),
        finding_id,
        agent_status: None,
        watchers: 0,
        audit_detail: None,
        review_summary: None,
    }
}

fn parse_reviewer_selection(raw: &[String]) -> Result<ReviewerSelection, HttpError> {
    if raw.is_empty() {
        return Ok(ReviewerSelection {
            include_codex: true,
            include_agy: true,
        });
    }
    let mut include_codex = false;
    let mut include_agy = false;
    for item in raw {
        match item.trim().to_ascii_lowercase().as_str() {
            REVIEWER_CODEX => include_codex = true,
            REVIEWER_AGY => include_agy = true,
            other => {
                return Err(ApiError::invalid_argument(format!(
                    "unsupported reviewer \"{other}\""
                ))
                .into());
            }
        }
    }
    Ok(ReviewerSelection {
        include_codex,
        include_agy,
    })
}

fn build_initial_run_seeds(selection: &ReviewerSelection) -> Vec<AuditRunSeed> {
    let mut seeds = vec![AuditRunSeed {
        node_key: NODE_KEY_GATE.to_string(),
        reviewer: REVIEWER_AGY.to_string(),
        node_kind: ReviewAuditNodeKind::Gate,
        label: "Gate".to_string(),
        status: ReviewAuditRunStatus::Queued,
        ..Default::default()
    }];
    if selection.include_codex {
        seeds.push(AuditRunSeed {
            node_key: NODE_KEY_CODEX_FULL.to_string(),
            reviewer: REVIEWER_CODEX.to_string(),
            node_kind: ReviewAuditNodeKind::Reviewer,
            label: "Codex Full".to_string(),
            status: ReviewAuditRunStatus::Queued,
            model: MODEL_CODEX_ASTRA.to_string(),
            reasoning_effort: EFFORT_ULTRA.to_string(),
            ..Default::default()
        });
    }
    if selection.include_agy {
        seeds.push(AuditRunSeed {
            node_key: NODE_KEY_PLANNER.to_string(),
            reviewer: REVIEWER_AGY.to_string(),
            node_kind: ReviewAuditNodeKind::Planner,
            label: "Planner".to_string(),
            status: ReviewAuditRunStatus::Queued,
            model: MODEL_GEMINI_NEON_HIGH.to_string(),
            reasoning_effort: EFFORT_HIGH.to_string(),
            ..Default::default()
        });
    }
    seeds.push(AuditRunSeed {
        node_key: NODE_KEY_SYNTHESIZER.to_string(),
        reviewer: REVIEWER_AGY.to_string(),
        node_kind: ReviewAuditNodeKind::Synthesizer,
        label: "Synthesizer".to_string(),
        status: ReviewAuditRunStatus::Queued,
        model: MODEL_GEMINI_HELIUM_MEDIUM.to_string(),
        reasoning_effort: EFFORT_MEDIUM.to_string(),
        ..Default::default()
    });
    seeds
}

fn build_retry_node_spec(detail: &ReviewAuditDetailResponse, node_key: &str) -> NodeSpec {
    if node_key == NODE_KEY_CODEX_FULL || node_key == REVIEWER_CODEX {
        return codex_full_node_spec();
    }
    if node_key == NODE_KEY_AGY_GENERAL || node_key == REVIEWER_AGY {
        return agy_general_node_spec();
    }
    let lens = lookup_specialist_lens(node_key);
    let run = detail.runs.iter().find(|r| r.node_key == node_key);
    NodeSpec {
        node_key: node_key.to_string(),
        reviewer: run
            .map(|r| r.reviewer.clone())
            .unwrap_or_else(|| REVIEWER_AGY.to_string()),
        lens: lens.map_or_else(String::new, |spec| spec.lens.to_string()),
        label: run
            .map(|r| r.label.clone())
            .or_else(|| lens.map(|spec| spec.label.to_string()))
            .unwrap_or_else(|| node_key.to_string()),
        model: run
            .map(|r| r.model.clone())
            .or_else(|| lens.map(|spec| spec.default_model.to_string()))
            .unwrap_or_default(),
        reasoning_effort: run
            .map(|r| r.reasoning_effort.clone())
            .or_else(|| lens.map(|spec| spec.default_effort.to_string()))
            .unwrap_or_default(),
        focus_md: run.map(|r| r.focus_md.clone()).unwrap_or_default(),
        target_bundles: run.map(|r| r.target_bundles.clone()).unwrap_or_default(),
        assigned_skills: run.map(|r| r.assigned_skills.clone()).unwrap_or_default(),
        enable_subagents: false,
        codex_profile: String::new(),
    }
}

fn map_workflow_error(err: WorkflowError) -> HttpError {
    match err {
        WorkflowError::AlreadyRunning => ApiError::conflict("workflow is already running").into(),
        WorkflowError::NotFound => ApiError::not_found("workflow not found").into(),
        WorkflowError::Other(msg) => ApiError::internal(msg).into(),
    }
}

fn run_status_label(status: ReviewAuditRunStatus) -> &'static str {
    match status {
        ReviewAuditRunStatus::Queued => "queued",
        ReviewAuditRunStatus::Running => "running",
        ReviewAuditRunStatus::Completed => "completed",
        ReviewAuditRunStatus::Failed => "failed",
        ReviewAuditRunStatus::Cancelled => "cancelled",
        ReviewAuditRunStatus::Skipped => "skipped",
    }
}
