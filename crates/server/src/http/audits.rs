//! HTTP handlers for `review_id`-scoped multi-agent audits, progress heartbeats, retries, and fix plans.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use futures::stream::{self, StreamExt as _};
use krakozhia_artifacts::{ArtifactKey, unpack_revision_files_async};
use krakozhia_protocol::audit::{
    AuditPromptRecord, RetryAuditNodeRequest, ReviewAudit, ReviewAuditDetailResponse,
    ReviewAuditMode, ReviewAuditStatus, ReviewStep, ReviewerScope, RunProgressUpdate,
    SetFindingDecisionRequest, StageConfirmedRequest, StartAuditRequest, SubmitFixPlanRequest,
};
use krakozhia_protocol::error::{ApiError, validate_review_id};
use krakozhia_protocol::review::{MAX_HTTP_BODY_BYTES, ReviewFile};
use krakozhia_protocol::temporal::{AuditManifest, AuditManifestSkill, PromptArchive};
use krakozhia_review_graph::{
    build_review_file_bundles, evaluate_gate_with_bundles, render_prior_triage_md,
    render_review_bundles_md,
};
use krakozhia_store::{SkillFilter, StoredRevision};
use serde::Deserialize;
use uuid::Uuid;

use super::{AppState, HttpError};
use crate::events::{AuditPublisher as _, audit_event};
use crate::workflows::client::WorkflowError;
use crate::workflows::review::{RetryStepSpec, ReviewWorkflowInput};

const MAX_CONCURRENT_PROMPT_FETCHES: usize = 8;

/// Request body for `POST /api/v1/reviews/{id}/audits/{audit_id}/cancel`.
#[derive(Debug, Default, Deserialize)]
pub struct CancelAuditRequest {
    /// Optional cancellation reason stored on the audit.
    #[serde(default)]
    pub reason: String,
}

/// Handles `GET /api/v1/reviews/{id}/audits`.
pub async fn handle_list_audits(
    State(state): State<AppState>,
    Path(review_id): Path<String>,
) -> Result<Json<Vec<ReviewAudit>>, HttpError> {
    validate_review_id(&review_id)?;
    let audits = state.store.list_audits(&review_id).await?;
    Ok(Json(audits))
}

/// Handles `POST /api/v1/reviews/{id}/audits`.
pub async fn handle_start_audit(
    State(state): State<AppState>,
    Path(review_id): Path<String>,
    Json(req): Json<StartAuditRequest>,
) -> Result<(StatusCode, Json<ReviewAuditDetailResponse>), HttpError> {
    validate_review_id(&review_id)?;
    let detail = start_audit_internal(&state, &review_id, &req, false)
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

async fn load_revision_files(
    state: &AppState,
    rev: &StoredRevision,
) -> Result<Vec<ReviewFile>, HttpError> {
    if rev.files.is_empty() {
        return Ok(Vec::new());
    }
    let key = ArtifactKey::parse(&rev.snapshot_key)
        .map_err(|err| ApiError::internal(format!("invalid snapshot key: {err}")))?;
    let archive = state
        .artifacts
        .get_bytes(&key)
        .await
        .map_err(|err| ApiError::internal(format!("load revision snapshot: {err}")))?;
    let metas: Vec<_> = rev.files.iter().map(|f| f.meta.clone()).collect();
    unpack_revision_files_async(archive, metas)
        .await
        .map_err(|err| ApiError::internal(format!("unpack revision snapshot: {err}")).into())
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

    let review_state = state.store.get_review_state(review_id).await?;
    let target_rev_num = if req.revision > 0 {
        req.revision
    } else {
        review_state.review.current_revision
    };
    let target_rev = review_state
        .revisions
        .iter()
        .find(|r| r.revision.revision == target_rev_num)
        .ok_or_else(|| ApiError::not_found(format!("revision {target_rev_num} not found")))?;

    let base_rev = if req.mode == ReviewAuditMode::Delta {
        if req.base_revision <= 0 || req.base_revision >= target_rev_num {
            return Err(ApiError::invalid_argument(
                "delta audit requires base_revision in 1..revision",
            )
            .into());
        }
        Some(
            review_state
                .revisions
                .iter()
                .find(|r| r.revision.revision == req.base_revision)
                .ok_or_else(|| {
                    ApiError::not_found(format!("base revision {} not found", req.base_revision))
                })?,
        )
    } else {
        None
    };

    let target_files = load_revision_files(state, target_rev).await?;
    let base_files = match base_rev {
        Some(rev) => Some(load_revision_files(state, rev).await?),
        None => None,
    };

    let bundled = build_review_file_bundles(&target_files);
    let gate = evaluate_gate_with_bundles(&bundled, base_files.as_deref());
    let bundles_md = render_review_bundles_md(&bundled.bundles, &bundled.skipped);
    let prior_triage_md = if let Some(base) = base_rev {
        review_state
            .latest_audit(Some(base.revision.revision))
            .map(|prior| render_prior_triage_md(&prior))
            .unwrap_or_default()
    } else {
        String::new()
    };

    let stored_skills = state
        .store
        .list_stored_skills(&SkillFilter {
            project: Some(review_state.review.project.clone()),
            include_general: true,
            languages: gate.languages.clone(),
            include_language_agnostic: true,
            file_paths: gate.touched_paths.clone(),
            ..Default::default()
        })
        .await?;
    let skills: Vec<AuditManifestSkill> = stored_skills
        .into_iter()
        .map(|sk| AuditManifestSkill {
            name: sk.summary.name,
            description: sk.summary.description,
            content_hash: sk.summary.content_hash,
            artifact_key: sk.artifact_key,
            overlay_md: sk.summary.overlay_md,
            path_patterns: sk.summary.path_patterns,
            lenses: sk.summary.lenses,
        })
        .collect();

    let created = state
        .store
        .create_audit(review_id, req, scope, gate.tiny_diff, only_if_first)
        .await?;
    if !created.created {
        return Ok(None);
    }
    let Some(mut detail) = created.detail else {
        return Ok(None);
    };

    let manifest_key = ArtifactKey::audit_manifest(&detail.audit.id)
        .map_err(|err| ApiError::internal(format!("build manifest key: {err}")))?;
    let manifest = AuditManifest {
        review_id: review_state.review.id.clone(),
        audit_id: detail.audit.id.clone(),
        title: review_state.review.title.clone(),
        project: review_state.review.project.clone(),
        repo_full_name: review_state.review.repo_full_name.clone(),
        branch: review_state.review.branch.clone(),
        base_ref: review_state.review.base_ref.clone(),
        base_sha: target_rev.revision.base_sha.clone(),
        revision: target_rev.revision.revision,
        mode: detail.audit.mode,
        base_revision: detail.audit.base_revision,
        snapshot_key: target_rev.snapshot_key.clone(),
        base_snapshot_key: base_rev.map(|r| r.snapshot_key.clone()),
        has_impact_md: !target_rev.revision.impact_md.trim().is_empty(),
        design_doc_md: review_state.review.design_doc_md.clone(),
        summary_md: target_rev.revision.summary_md.clone(),
        step_summary_md: target_rev.revision.step_summary_md.clone(),
        tests: target_rev.revision.tests.clone(),
        diagram_mermaid: target_rev.revision.diagram_mermaid.clone(),
        bundle_count: gate.bundles.len(),
        bundles_md,
        prior_triage_md,
        gate,
        skills,
    };

    if let Err(err) = state.artifacts.put_json(&manifest_key, &manifest).await {
        cancel_failed_start(
            state,
            &detail.audit.review_id,
            &detail.audit.id,
            &format!("failed to upload manifest: {err}"),
        )
        .await;
        return Err(ApiError::internal(format!("upload audit manifest: {err}")).into());
    }

    state
        .hub
        .reopen_audit_progress(&detail.audit.id, detail.clone());

    let node_sessions: BTreeMap<String, String> = created.prior_sessions;
    let wf_input = ReviewWorkflowInput {
        review_id: detail.audit.review_id.clone(),
        audit_id: detail.audit.id.clone(),
        revision: detail.audit.revision,
        mode: detail.audit.mode,
        base_revision: detail.audit.base_revision,
        reviewer_scope: scope,
        manifest_key: manifest_key.to_string(),
        tiny_diff: manifest.gate.tiny_diff,
        first_finding_id: created.first_finding_id,
        node_sessions,
        only_step: None,
    };

    let started = match launcher.start_review_workflow(wf_input).await {
        Ok(started) => started,
        Err(err) => {
            cancel_failed_start(
                state,
                &detail.audit.review_id,
                &detail.audit.id,
                &format!("failed to start workflow: {err}"),
            )
            .await;
            return Err(map_workflow_error(err));
        }
    };

    let run_id = started.run_id.unwrap_or_default();
    if let Err(err) = state
        .store
        .set_audit_workflow_run(&detail.audit.review_id, &detail.audit.id, &run_id)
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
                detail.audit.status.as_str(),
                0,
            ),
            Some(detail.clone()),
            false,
            &format!("audit rev {} - {mode_label}", detail.audit.revision),
        )
        .await;
    Ok(Some(detail))
}

async fn cancel_failed_start(state: &AppState, review_id: &str, audit_id: &str, reason: &str) {
    if let Ok(res) = state.store.cancel_audit(review_id, audit_id, reason).await {
        state.hub.clear_audit_progress(&res.detail.audit.id);
        state
            .publish_audit_event(
                audit_event(
                    "audit.updated",
                    &res.detail.audit.review_id,
                    res.detail.audit.revision,
                    &res.detail.audit.id,
                    res.detail.audit.status.as_str(),
                    0,
                ),
                Some(res.detail),
                false,
                "",
            )
            .await;
    }
}

/// Handles `GET /api/v1/reviews/{id}/audits/{audit_id}`.
pub async fn handle_get_audit(
    State(state): State<AppState>,
    Path((review_id, audit_id)): Path<(String, String)>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    validate_review_id(&review_id)?;
    let detail = state.store.get_audit_detail(&review_id, &audit_id).await?;
    Ok(Json(state.decorate_audit_detail(detail)))
}

/// Handles `POST /api/v1/reviews/{id}/audits/{audit_id}/cancel`.
pub async fn handle_cancel_audit(
    State(state): State<AppState>,
    Path((review_id, audit_id)): Path<(String, String)>,
    body: Option<Json<CancelAuditRequest>>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    validate_review_id(&review_id)?;
    let reason = body
        .map(|Json(req)| req.reason.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "cancelled by user".to_string());
    let res = state
        .store
        .cancel_audit(&review_id, &audit_id, &reason)
        .await?;
    state.hub.clear_audit_progress(&audit_id);
    state.cancel_audit_workflows_best_effort(&audit_id).await;

    let detail = state.decorate_audit_detail(res.detail);
    state
        .publish_audit_event(
            audit_event(
                "audit.updated",
                &detail.audit.review_id,
                detail.audit.revision,
                &detail.audit.id,
                detail.audit.status.as_str(),
                0,
            ),
            Some(detail.clone()),
            false,
            &format!("audit rev {} - cancelled", detail.audit.revision),
        )
        .await;
    Ok(Json(detail))
}

/// Handles `GET /api/v1/reviews/{id}/audits/{audit_id}/prompts` with bounded concurrent fetches and 64 MiB cap.
pub async fn handle_get_audit_prompts(
    State(state): State<AppState>,
    Path((review_id, audit_id)): Path<(String, String)>,
) -> Result<Json<Vec<AuditPromptRecord>>, HttpError> {
    validate_review_id(&review_id)?;
    let rows = state.store.get_audit_prompts(&review_id, &audit_id).await?;
    let fetched = stream::iter(rows)
        .map(|row| {
            let artifacts = state.artifacts.clone();
            let audit_id = audit_id.clone();
            async move {
                let Ok(key) = ArtifactKey::parse(&row.artifact_key) else {
                    tracing::warn!(
                        audit_id,
                        prompt_id = row.id,
                        "skipping invalid prompt artifact key"
                    );
                    return Ok(None);
                };
                match artifacts.get_json_zst::<PromptArchive>(&key).await {
                    Ok(archive) => Ok(Some(AuditPromptRecord {
                        id: row.id,
                        audit_id: row.audit_id,
                        node_key: row.node_key,
                        attempt: row.attempt,
                        phase: row.phase,
                        prompt_md: archive.prompt_md,
                        injected_context: archive.injected_context,
                        created_at: row.created_at,
                    })),
                    Err(err) if err.is_not_found() => {
                        tracing::warn!(audit_id, key = %key, "prompt archive missing in RustFS; skipping");
                        Ok(None)
                    }
                    Err(err) => Err(ApiError::internal(format!("load prompt archive: {err}"))),
                }
            }
        })
        .buffered(MAX_CONCURRENT_PROMPT_FETCHES)
        .collect::<Vec<_>>()
        .await;

    let mut out = Vec::with_capacity(fetched.len());
    let mut total_bytes = 0usize;
    for item in fetched {
        let Some(rec) = item? else {
            continue;
        };
        let rec_bytes = rec.prompt_md.len()
            + rec
                .injected_context
                .iter()
                .map(|c| c.content_md.len() + c.name.len() + c.description.len())
                .sum::<usize>();
        total_bytes = total_bytes.saturating_add(rec_bytes);
        if total_bytes > MAX_HTTP_BODY_BYTES {
            return Err(
                ApiError::invalid_argument("prompt archives exceed 64 MiB response limit").into(),
            );
        }
        out.push(rec);
    }
    Ok(Json(out))
}

/// Handles `POST /api/v1/reviews/{id}/audits/{audit_id}/steps/{step}/progress` without DB reads.
pub async fn handle_step_progress(
    State(state): State<AppState>,
    Path((review_id, audit_id, step_raw)): Path<(String, String, String)>,
    Json(update): Json<RunProgressUpdate>,
) -> Result<StatusCode, HttpError> {
    validate_review_id(&review_id)?;
    let clean_audit = audit_id.trim();
    if clean_audit.is_empty() {
        return Err(ApiError::invalid_argument("audit_id is required").into());
    }
    let step = ReviewStep::from_node_key(&step_raw)?;
    let (accepted, cached_detail) =
        state
            .hub
            .record_progress(&review_id, clean_audit, step, &update);
    if !accepted {
        return Ok(StatusCode::NO_CONTENT);
    }

    let prompt_key = update.prompt_key.trim();
    if !prompt_key.is_empty()
        && ArtifactKey::parse(prompt_key).is_ok()
        && state.hub.claim_prompt_key(clean_audit, prompt_key)
        && let Err(err) = state
            .store
            .record_prompt_key(&review_id, clean_audit, step, prompt_key, update.attempt)
            .await
    {
        state.hub.release_prompt_key(clean_audit, prompt_key);
        tracing::warn!(
            review_id,
            audit_id = clean_audit,
            step = step.node_key(),
            error = %err,
            "failed to register mid-run prompt key"
        );
    }

    if let Some(detail) = cached_detail {
        state
            .publish_audit_event(
                audit_event(
                    "audit.updated",
                    &review_id,
                    detail.audit.revision,
                    clean_audit,
                    "running",
                    0,
                ),
                Some(detail),
                true,
                "",
            )
            .await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Handles `POST /api/v1/reviews/{id}/audits/{audit_id}/steps/{step}/retry`.
pub async fn handle_retry_audit_step(
    State(state): State<AppState>,
    Path((review_id, audit_id, step_raw)): Path<(String, String, String)>,
    _body: Option<Json<RetryAuditNodeRequest>>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    validate_review_id(&review_id)?;
    let Some(launcher) = &state.launcher else {
        return Err(ApiError::internal("temporal audit workflow is not configured").into());
    };
    let step = ReviewStep::from_node_key(&step_raw)?;
    let manifest_key = ArtifactKey::audit_manifest(&audit_id)
        .map_err(|err| ApiError::internal(format!("build manifest key: {err}")))?;

    let reset = state
        .store
        .reset_step_for_retry(&review_id, &audit_id, step)
        .await?;

    let existing_findings_key = if !reset.preserved_findings.is_empty()
        || step == ReviewStep::Synthesizer
    {
        let token = Uuid::new_v4().simple().to_string();
        let key = ArtifactKey::audit_existing_findings(&audit_id, &token)
            .map_err(|err| ApiError::internal(format!("build existing findings key: {err}")))?;
        if let Err(err) = state
            .artifacts
            .put_json(&key, &reset.preserved_findings)
            .await
        {
            let _ = state
                .store
                .revert_step_retry(
                    &review_id,
                    &audit_id,
                    step,
                    reset.previous_audit_status,
                    &reset.previous_audit_error,
                    &reset.previous_run_error,
                )
                .await;
            return Err(
                ApiError::internal(format!("upload existing findings snapshot: {err}")).into(),
            );
        }
        Some(key.to_string())
    } else {
        None
    };

    state
        .hub
        .reopen_audit_progress(&reset.detail.audit.id, reset.detail.clone());

    let input = ReviewWorkflowInput {
        review_id: reset.detail.audit.review_id.clone(),
        audit_id: reset.detail.audit.id.clone(),
        revision: reset.detail.audit.revision,
        mode: reset.detail.audit.mode,
        base_revision: reset.detail.audit.base_revision,
        reviewer_scope: reset.detail.audit.reviewer_scope,
        manifest_key: manifest_key.to_string(),
        tiny_diff: false,
        first_finding_id: reset.first_finding_id,
        node_sessions: BTreeMap::new(),
        only_step: Some(RetryStepSpec {
            step,
            focus_bullets: reset.focus_bullets,
            target_bundles: reset.target_bundles,
            assigned_skills: reset.assigned_skills,
            existing_findings_key,
            prior_session_id: reset.prior_session_id,
        }),
    };

    if let Err(err) = launcher.start_review_workflow(input).await {
        state.hub.clear_audit_progress(&audit_id);
        if let Err(rev_err) = state
            .store
            .revert_step_retry(
                &review_id,
                &audit_id,
                step,
                reset.previous_audit_status,
                &reset.previous_audit_error,
                &reset.previous_run_error,
            )
            .await
        {
            tracing::warn!(audit_id, step = step.node_key(), error = %rev_err, "failed to revert step retry after launcher error");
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
                detail.audit.status.as_str(),
                0,
            ),
            Some(detail.clone()),
            false,
            "",
        )
        .await;
    Ok(Json(detail))
}

/// Handles `PATCH /api/v1/reviews/{id}/audits/{audit_id}/findings/{finding_id}/decision`.
pub async fn handle_set_finding_decision(
    State(state): State<AppState>,
    Path((review_id, audit_id, finding_id)): Path<(String, String, i64)>,
    Json(req): Json<SetFindingDecisionRequest>,
) -> Result<Json<ReviewAuditDetailResponse>, HttpError> {
    validate_review_id(&review_id)?;
    let detail = state
        .store
        .set_finding_decision(&review_id, &audit_id, finding_id, &req)
        .await?;
    let detail = state.decorate_audit_detail(detail);
    state
        .publish_audit_event(
            audit_event(
                "audit.updated",
                &detail.audit.review_id,
                detail.audit.revision,
                &detail.audit.id,
                detail.audit.status.as_str(),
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
                detail.audit.status.as_str(),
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
            detail.audit.status.as_str()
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
                detail.audit.status.as_str(),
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
                        detail.audit.status.as_str(),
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
