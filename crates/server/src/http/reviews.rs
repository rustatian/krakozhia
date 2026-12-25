//! HTTP handlers for reviews, immutable RustFS snapshots, revisions, and SSE event streams.

use std::convert::Infallible;
use std::str::FromStr;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use futures::Stream;
use futures_util::{StreamExt as _, stream};
use krakozhia_artifacts::{
    ArtifactKey, pack_revision_files_tar_zst_async, unpack_revision_files_async,
};
use krakozhia_protocol::error::{ApiError, validate_review_id};
use krakozhia_protocol::events::{
    ReviewEvent, ReviewInitialState, StreamRole, WorkspaceActivityItem, WorkspaceActivityKind,
    WorkspaceDelta, WorkspaceDeltaChange,
};
use krakozhia_protocol::review::{
    AddRevisionRequest, CreateReviewRequest, CreateReviewResponse, Review, ReviewDetail,
    ReviewFile, ReviewFileInput, ReviewStatus, ReviewSummary, SaveReviewNotesRequest,
    SaveReviewNotesResponse, UpdateReviewStatusRequest,
};
use krakozhia_review_graph::{build_review_file_bundles, render_review_bundles_md};
use krakozhia_store::{NewRevisionParams, ReviewState, format_review_url};
use serde::Deserialize;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use super::{AppState, HttpError};
use crate::events::AgentPresenceGuard;

const DEFAULT_WORKSPACE_REVIEWS_LIMIT: i64 = 50;
const DEFAULT_WORKSPACE_ACTIVITY_LIMIT: i64 = 50;
const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const DELETE_PREFIX_ATTEMPTS: usize = 3;

/// Query parameters for `GET /api/v1/reviews`.
#[derive(Debug, Default, Deserialize)]
pub struct ListReviewsQuery {
    /// Optional project filter.
    pub project: Option<String>,
    /// Optional lifecycle status filter (`"all"` includes archived rows).
    pub status: Option<String>,
    /// Include archived reviews when no status filter is given.
    #[serde(default)]
    pub include_archived: bool,
    /// Maximum rows to return (default 50).
    pub limit: Option<i64>,
}

/// Query parameters for `GET /api/v1/reviews/{id}`.
#[derive(Debug, Default, Deserialize)]
pub struct GetReviewQuery {
    /// Optional revision number (`0` or omitted returns the latest revision).
    pub revision: Option<i32>,
    /// Include full before/after file bodies from RustFS when true (default true).
    pub include_files: Option<bool>,
}

/// Query parameters for `GET /api/v1/workspace/events`.
#[derive(Debug, Default, Deserialize)]
pub struct WorkspaceEventsQuery {
    /// Maximum open reviews in the initial snapshot (default 50).
    pub reviews_limit: Option<i64>,
    /// Maximum activity items in the initial snapshot (default 50).
    pub activity_limit: Option<i64>,
}

/// Query parameters for `GET /api/v1/reviews/{id}/events`.
#[derive(Debug, Default, Deserialize)]
pub struct ReviewEventsQuery {
    /// Stream role (`viewer`, `agent`, or `watcher`).
    #[serde(default)]
    pub role: StreamRole,
    /// Suppress immediate `review.status=approved` close when reattaching as an agent.
    #[serde(default)]
    pub ignore_approved: bool,
    /// Revision at which approval suppression applies.
    #[serde(default)]
    pub ignore_approved_revision: i32,
}

/// Handles `POST /api/v1/reviews` by validating, packing an immutable snapshot, and inserting JSONB state.
pub async fn handle_create_review(
    State(state): State<AppState>,
    Json(req): Json<CreateReviewRequest>,
) -> Result<(StatusCode, Json<CreateReviewResponse>), HttpError> {
    // Validate inputs and generate review_id before uploading to RustFS so bad payloads leave no orphans.
    let probe_params = NewRevisionParams {
        repo_full_name: req.repo_full_name,
        title: req.title,
        branch: req.branch,
        base_ref: req.base_ref,
        base_sha: req.base_sha,
        head_sha: req.head_sha,
        design_doc_md: req.design_doc_md,
        impact_md: req.impact_md,
        snapshot_origin: req.snapshot_origin,
        source_agent: req.source_agent,
        snapshot_key: "pending".to_string(),
        files: req.files,
    };
    let mut draft = ReviewState::create(&req.project, &probe_params, Utc::now())?;
    let snapshot_key = ArtifactKey::revision_snapshot(&draft.review.id, 1)
        .map_err(|err| ApiError::internal(format!("build snapshot key: {err}")))?;
    let bundles_md = render_bundles_for_inputs(&draft.review.id, 1, &probe_params.files);
    let tarball = pack_revision_files_tar_zst_async(
        probe_params.files.clone(),
        bundles_md,
        probe_params.impact_md.clone(),
    )
    .await
    .map_err(|err| ApiError::internal(format!("pack revision snapshot: {err}")))?;
    state
        .artifacts
        .put_bytes(&snapshot_key, tarball)
        .await
        .map_err(|err| ApiError::internal(format!("upload revision snapshot: {err}")))?;

    draft.revisions[0].snapshot_key = snapshot_key.to_string();
    let saved = state.store.insert_review_state(&draft).await?;
    let resp = CreateReviewResponse {
        review_id: saved.review.id.clone(),
        project: saved.review.project.clone(),
        revision: 1,
        status: saved.review.status,
        url: format_review_url(&state.public_url, &saved.review.id),
        files: saved.file_manifests(1),
    };
    let activity = WorkspaceActivityItem {
        seq: 0,
        kind: WorkspaceActivityKind::Review,
        action: "created".to_string(),
        project: saved.review.project.clone(),
        target_id: saved.review.id.clone(),
        title: saved.review.title.clone(),
        detail: format!("rev 1 - {}", saved.review.status.as_str()),
        occurred_at: Some(Utc::now()),
    };
    state
        .publisher
        .publish_workspace_review_refresh(&saved.review.id, true, Some(activity))
        .await;
    Ok((StatusCode::CREATED, Json(resp)))
}

/// Handles `GET /api/v1/reviews`.
pub async fn handle_list_reviews(
    State(state): State<AppState>,
    Query(query): Query<ListReviewsQuery>,
) -> Result<Json<Vec<ReviewSummary>>, HttpError> {
    let (status, include_archived) = match query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) if raw.eq_ignore_ascii_case("all") => (None, true),
        Some(raw) => (Some(ReviewStatus::from_str(raw)?), query.include_archived),
        None => (None, query.include_archived),
    };
    let limit = query.limit.unwrap_or(50);
    let mut rows = state
        .store
        .list_reviews(query.project.as_deref(), status, include_archived, limit)
        .await?;
    for row in &mut rows {
        row.url = format_review_url(&state.public_url, &row.review.id);
    }
    Ok(Json(rows))
}

/// Handles `GET /api/v1/reviews/{id}`, reading RustFS only when `include_files=true`.
pub async fn handle_get_review(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<GetReviewQuery>,
) -> Result<Json<ReviewDetail>, HttpError> {
    validate_review_id(&id)?;
    let include_files = query.include_files.unwrap_or(true);
    let loaded = state.store.get_review_detail(&id, query.revision).await?;
    let mut detail = loaded.detail;
    let snapshot_key_raw = loaded.snapshot_key;
    let stored_files = loaded.files;
    detail.url = format_review_url(&state.public_url, &detail.review.id);
    detail.agent_online = state.hub.is_agent_online(&detail.review.id);
    if include_files && !stored_files.is_empty() {
        let key = ArtifactKey::parse(&snapshot_key_raw)
            .map_err(|err| ApiError::internal(format!("invalid snapshot key: {err}")))?;
        let archive = state
            .artifacts
            .get_bytes(&key)
            .await
            .map_err(|err| ApiError::internal(format!("load revision snapshot: {err}")))?;
        let metas: Vec<_> = stored_files.into_iter().map(|f| f.meta).collect();
        detail.files = unpack_revision_files_async(archive, metas)
            .await
            .map_err(|err| ApiError::internal(format!("unpack revision snapshot: {err}")))?;
    }
    if let Some(audit) = detail.latest_audit.take() {
        let audit = state.publisher.decorate_audit_detail(audit);
        detail.audit_workflow_url = audit.workflow_url.clone();
        detail.latest_audit = Some(audit);
    }
    Ok(Json(detail))
}

/// Handles `PATCH /api/v1/reviews/{id}/status`.
pub async fn handle_update_review_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateReviewStatusRequest>,
) -> Result<Json<Review>, HttpError> {
    validate_review_id(&id)?;
    let updated = state
        .store
        .update_review_status(&id, req.status, req.expected_revision)
        .await?;
    if matches!(
        updated.status,
        ReviewStatus::Approved | ReviewStatus::Archived
    ) {
        let reason = if updated.status == ReviewStatus::Approved {
            "review approved"
        } else {
            "review archived"
        };
        state.cancel_active_audits(&id, None, None, reason).await;
    }

    let status_label = updated.status.as_str().to_string();
    let summary = state.store.review_summary(&id).await.ok().map(|mut s| {
        s.url = format_review_url(&state.public_url, &s.review.id);
        Box::new(s)
    });
    state.hub.publish_review_event(ReviewEvent {
        event: "review.status".to_string(),
        review_id: id.clone(),
        revision: updated.current_revision,
        status: status_label.clone(),
        audit_id: String::new(),
        audit_status: String::new(),
        finding_id: 0,
        agent_status: None,
        watchers: 0,
        audit_detail: None,
        review_summary: summary,
    });
    let activity = WorkspaceActivityItem {
        seq: 0,
        kind: WorkspaceActivityKind::Review,
        action: status_label.clone(),
        project: updated.project.clone(),
        target_id: updated.id.clone(),
        title: updated.title.clone(),
        detail: format!("rev {} - {status_label}", updated.current_revision),
        occurred_at: Some(Utc::now()),
    };
    state
        .publisher
        .publish_workspace_review_refresh(&id, false, Some(activity))
        .await;
    Ok(Json(updated))
}

/// Handles `DELETE /api/v1/reviews/{id}`, cancelling workflows and deleting owned RustFS prefixes.
pub async fn handle_delete_review(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, HttpError> {
    validate_review_id(&id)?;
    let deleted = state.store.delete_review(&id).await?;

    for audit_id in &deleted.active_audit_ids {
        state.hub.clear_audit_progress(audit_id);
        state.cancel_audit_workflows_best_effort(audit_id).await;
    }
    let mut prefixes = Vec::with_capacity(deleted.audit_ids.len() + 1);
    prefixes.push(format!("revisions/{}/", deleted.review_id));
    for audit_id in &deleted.audit_ids {
        prefixes.push(format!("audits/{audit_id}/"));
    }
    delete_prefixes_with_retry(&state.artifacts, prefixes).await;

    state.hub.publish_review_event(ReviewEvent {
        event: "review.deleted".to_string(),
        review_id: id.clone(),
        revision: 0,
        status: String::new(),
        audit_id: String::new(),
        audit_status: String::new(),
        finding_id: 0,
        agent_status: None,
        watchers: 0,
        audit_detail: None,
        review_summary: None,
    });
    state
        .hub
        .publish_workspace_delta(WorkspaceDeltaChange::ReviewRemovedId(id.clone()));
    if let Ok(snapshot) = state.store.workspace_snapshot(1, 1).await {
        state
            .hub
            .publish_workspace_delta(WorkspaceDeltaChange::ProjectsUpdated(snapshot.projects));
        state
            .hub
            .publish_workspace_delta(WorkspaceDeltaChange::StatsUpdated(snapshot.stats));
    }
    state
        .hub
        .publish_workspace_delta(WorkspaceDeltaChange::ActivityAppended(
            WorkspaceActivityItem {
                seq: 0,
                kind: WorkspaceActivityKind::Review,
                action: "deleted".to_string(),
                project: deleted.project,
                target_id: id,
                title: deleted.title,
                detail: "deleted".to_string(),
                occurred_at: Some(Utc::now()),
            },
        ));
    Ok(StatusCode::NO_CONTENT)
}

/// Handles `POST /api/v1/reviews/{id}/revisions`.
pub async fn handle_add_revision(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<AddRevisionRequest>,
) -> Result<(StatusCode, Json<CreateReviewResponse>), HttpError> {
    validate_review_id(&id)?;
    let existing = state.store.get_review_state(&id).await?;
    let params = NewRevisionParams {
        repo_full_name: req.repo_full_name,
        title: req.title,
        branch: String::new(),
        base_ref: String::new(),
        base_sha: req.base_sha,
        head_sha: req.head_sha,
        design_doc_md: req.design_doc_md,
        impact_md: req.impact_md,
        snapshot_origin: req.snapshot_origin,
        source_agent: req.source_agent,
        snapshot_key: "pending".to_string(),
        files: req.files,
    };
    // Validate revision inputs against a clone before uploading any snapshot blob to RustFS.
    let mut probe = existing;
    let probed_rev = probe.add_revision(&params, None, Utc::now())?;
    let snapshot_key = ArtifactKey::revision_snapshot(&id, probed_rev)
        .map_err(|err| ApiError::internal(format!("build snapshot key: {err}")))?;
    let bundles_md = render_bundles_for_inputs(&id, probed_rev, &params.files);
    let tarball = pack_revision_files_tar_zst_async(
        params.files.clone(),
        bundles_md,
        params.impact_md.clone(),
    )
    .await
    .map_err(|err| ApiError::internal(format!("pack revision snapshot: {err}")))?;
    state
        .artifacts
        .put_bytes(&snapshot_key, tarball)
        .await
        .map_err(|err| ApiError::internal(format!("upload revision snapshot: {err}")))?;

    let mut upload_params = params;
    upload_params.snapshot_key = snapshot_key.to_string();
    let (saved, rev) = state
        .store
        .add_review_revision(&id, &upload_params, Some(probed_rev))
        .await?;
    let reason = format!("superseded by revision {rev}");
    state
        .cancel_active_audits(&id, Some(rev), None, &reason)
        .await;

    let summary = state.store.review_summary(&id).await.ok().map(|mut s| {
        s.url = format_review_url(&state.public_url, &s.review.id);
        Box::new(s)
    });
    state.hub.publish_review_event(ReviewEvent {
        event: "revision.created".to_string(),
        review_id: saved.review.id.clone(),
        revision: rev,
        status: saved.review.status.as_str().to_string(),
        audit_id: String::new(),
        audit_status: String::new(),
        finding_id: 0,
        agent_status: None,
        watchers: 0,
        audit_detail: None,
        review_summary: summary,
    });
    state
        .publisher
        .publish_workspace_review_refresh(&saved.review.id, false, None)
        .await;
    Ok((
        StatusCode::CREATED,
        Json(CreateReviewResponse {
            review_id: saved.review.id.clone(),
            project: saved.review.project.clone(),
            revision: rev,
            status: saved.review.status,
            url: format_review_url(&state.public_url, &saved.review.id),
            files: saved.file_manifests(rev),
        }),
    ))
}

/// Saves review notes, emits `revision.ready`, and triggers an automatic audit when enabled.
pub async fn save_review_notes_and_notify(
    state: &AppState,
    req: &SaveReviewNotesRequest,
) -> Result<SaveReviewNotesResponse, HttpError> {
    let mut resp = state
        .store
        .save_review_notes(req, &state.public_url)
        .await?;
    resp.url = format_review_url(&state.public_url, &resp.review_id);
    state.hub.note_agent_activity(&resp.review_id);

    let status_label = resp.status.as_str().to_string();
    let summary = state
        .store
        .review_summary(&resp.review_id)
        .await
        .ok()
        .map(|mut s| {
            s.url = format_review_url(&state.public_url, &s.review.id);
            Box::new(s)
        });
    let (project, title) = match summary.as_deref() {
        Some(s) => (s.review.project.clone(), s.review.title.clone()),
        None => (String::new(), resp.review_id.clone()),
    };
    state.hub.publish_review_event(ReviewEvent {
        event: "revision.ready".to_string(),
        review_id: resp.review_id.clone(),
        revision: resp.revision,
        status: status_label.clone(),
        audit_id: String::new(),
        audit_status: String::new(),
        finding_id: 0,
        agent_status: None,
        watchers: 0,
        audit_detail: None,
        review_summary: summary,
    });
    state
        .publisher
        .publish_workspace_review_refresh(
            &resp.review_id,
            false,
            Some(WorkspaceActivityItem {
                seq: 0,
                kind: WorkspaceActivityKind::Review,
                action: "ready".to_string(),
                project,
                target_id: resp.review_id.clone(),
                title,
                detail: format!("rev {} - {status_label}", resp.revision),
                occurred_at: Some(Utc::now()),
            }),
        )
        .await;

    if !req.skip_audit && state.launcher.is_some() {
        super::audits::spawn_auto_audit(state.clone(), resp.review_id.clone(), resp.revision);
    }
    Ok(resp)
}

/// Handles `GET /api/v1/workspace/events` SSE stream.
pub async fn handle_workspace_events(
    State(state): State<AppState>,
    Query(query): Query<WorkspaceEventsQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, HttpError> {
    let reviews_limit = query
        .reviews_limit
        .unwrap_or(DEFAULT_WORKSPACE_REVIEWS_LIMIT);
    let activity_limit = query
        .activity_limit
        .unwrap_or(DEFAULT_WORKSPACE_ACTIVITY_LIMIT);

    let sub = state.hub.subscribe_workspace();
    let mut snapshot = state
        .store
        .workspace_snapshot(reviews_limit, activity_limit)
        .await?;
    snapshot.seq = sub.snapshot_seq;
    snapshot.health = state.hub.workspace_health("ok");
    for row in &mut snapshot.reviews {
        row.url = format_review_url(&state.public_url, &row.review.id);
    }

    let snapshot_json = serde_json::to_string(&snapshot)
        .map_err(|_| ApiError::internal("failed to serialize workspace snapshot"))?;
    let initial = Event::default().event("snapshot").data(snapshot_json);
    let initial_stream = stream::once(async move { Ok::<Event, Infallible>(initial) });
    let delta_stream = stream::unfold(
        WorkspaceStreamState {
            rx: sub.rx,
            min_seq: sub.snapshot_seq,
            shutdown: state.hub.shutdown_token(),
        },
        |mut st| async move {
            loop {
                let recv = tokio::select! {
                    biased;
                    () = st.shutdown.cancelled() => return None,
                    res = st.rx.recv() => res,
                };
                match recv {
                    Ok(delta) => {
                        if delta.seq <= st.min_seq {
                            continue;
                        }
                        st.min_seq = delta.seq;
                        let Ok(payload) = serde_json::to_string(&delta) else {
                            continue;
                        };
                        return Some((
                            Ok::<Event, Infallible>(Event::default().event("delta").data(payload)),
                            st,
                        ));
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "workspace SSE subscriber lagged; closing stream");
                        return None;
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    );

    Ok(Sse::new(initial_stream.chain(delta_stream)).keep_alive(
        KeepAlive::new()
            .interval(SSE_KEEPALIVE_INTERVAL)
            .text("keepalive"),
    ))
}

struct WorkspaceStreamState {
    rx: broadcast::Receiver<WorkspaceDelta>,
    min_seq: u64,
    shutdown: CancellationToken,
}

/// Handles `GET /api/v1/reviews/{id}/events` SSE stream.
pub async fn handle_review_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<ReviewEventsQuery>,
) -> Result<Response, HttpError> {
    validate_review_id(&id)?;
    if query.ignore_approved_revision < 0 {
        return Err(
            ApiError::invalid_argument("ignore_approved_revision must be non-negative").into(),
        );
    }
    let is_agent = query.role == StreamRole::Agent;
    let sub = state.hub.subscribe_review(&id, is_agent);
    let watch_state = state.store.get_review_watch_state(&id).await?;
    let initial = ReviewInitialState {
        review_id: id.clone(),
        review_status: watch_state.status,
        current_revision: watch_state.current_revision,
        agent_status: sub.initial_agent_status,
        watchers: sub.initial_watchers,
    };
    let initial_json = serde_json::to_string(&initial)
        .map_err(|_| ApiError::internal("failed to serialize initial review state"))?;

    let mut prelude = vec![Event::default().event("initial_state").data(initial_json)];
    let ignore_approved = is_agent
        && query.ignore_approved
        && watch_state.status == ReviewStatus::Approved
        && (query.ignore_approved_revision == 0
            || watch_state.current_revision <= query.ignore_approved_revision);
    let suppressed_rev = if ignore_approved {
        if query.ignore_approved_revision > 0 {
            query.ignore_approved_revision
        } else {
            watch_state.current_revision
        }
    } else {
        0
    };

    let mut close_after_prelude = false;
    if is_agent {
        if watch_state.status == ReviewStatus::Archived
            || (watch_state.status == ReviewStatus::Approved && !ignore_approved)
        {
            let ev = ReviewEvent {
                event: "review.status".to_string(),
                review_id: id.clone(),
                revision: watch_state.current_revision,
                status: watch_state.status.as_str().to_string(),
                audit_id: String::new(),
                audit_status: String::new(),
                finding_id: 0,
                agent_status: None,
                watchers: 0,
                audit_detail: None,
                review_summary: None,
            };
            if let Ok(json) = serde_json::to_string(&ev) {
                prelude.push(Event::default().event("review.status").data(json));
            }
            close_after_prelude = true;
        } else if let Ok(Some(wakeup)) = state.store.get_pending_audit_wakeup(&id).await {
            let ev = ReviewEvent {
                event: wakeup.event.clone(),
                review_id: id.clone(),
                revision: wakeup.revision,
                status: String::new(),
                audit_id: wakeup.audit_id,
                audit_status: wakeup.audit_status,
                finding_id: 0,
                agent_status: None,
                watchers: 0,
                audit_detail: None,
                review_summary: None,
            };
            if let Ok(json) = serde_json::to_string(&ev) {
                prelude.push(Event::default().event(wakeup.event).data(json));
            }
        }
    }

    if close_after_prelude {
        drop(sub);
        let events = prelude.into_iter().map(Ok::<Event, Infallible>);
        return Ok(Sse::new(stream::iter(events))
            .keep_alive(
                KeepAlive::new()
                    .interval(SSE_KEEPALIVE_INTERVAL)
                    .text("keepalive"),
            )
            .into_response());
    }

    let prelude_events: Vec<_> = prelude.into_iter().map(Ok::<Event, Infallible>).collect();
    let stream_state = ReviewStreamState {
        rx: sub.rx,
        _guard: sub.guard,
        shutdown: state.hub.shutdown_token(),
        ignore_approved,
        suppressed_rev,
        done: false,
    };
    let live_stream = stream::unfold(stream_state, |mut st| async move {
        if st.done {
            return None;
        }
        loop {
            let recv = tokio::select! {
                biased;
                () = st.shutdown.cancelled() => return None,
                res = st.rx.recv() => res,
            };
            match recv {
                Ok(ev) => {
                    let is_approved_status = ev.event == "review.status" && ev.status == "approved";
                    if ev.event == "revision.created"
                        || ev.event == "revision.ready"
                        || (ev.event == "review.status" && ev.status != "approved")
                        || (is_approved_status
                            && st.suppressed_rev > 0
                            && ev.revision > st.suppressed_rev)
                    {
                        st.ignore_approved = false;
                        st.suppressed_rev = 0;
                    }
                    if st.ignore_approved && is_approved_status {
                        continue;
                    }
                    if ev.event == "review.deleted" {
                        st.done = true;
                    }
                    let Ok(payload) = serde_json::to_string(&ev) else {
                        continue;
                    };
                    return Some((
                        Ok::<Event, Infallible>(Event::default().event(ev.event).data(payload)),
                        st,
                    ));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "review SSE subscriber lagged; closing stream");
                    return None;
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    Ok(Sse::new(stream::iter(prelude_events).chain(live_stream))
        .keep_alive(
            KeepAlive::new()
                .interval(SSE_KEEPALIVE_INTERVAL)
                .text("keepalive"),
        )
        .into_response())
}

struct ReviewStreamState {
    rx: broadcast::Receiver<ReviewEvent>,
    _guard: Option<AgentPresenceGuard>,
    shutdown: CancellationToken,
    ignore_approved: bool,
    suppressed_rev: i32,
    done: bool,
}

fn render_bundles_for_inputs(review_id: &str, revision: i32, inputs: &[ReviewFileInput]) -> String {
    let files: Vec<ReviewFile> = inputs
        .iter()
        .enumerate()
        .map(|(idx, f)| ReviewFile {
            id: (idx + 1) as i64,
            review_id: review_id.to_string(),
            revision,
            path: f.path.clone(),
            old_path: f.old_path.clone(),
            change_type: f.change_type,
            language: f.language.clone(),
            added_lines: f.added_lines,
            deleted_lines: f.deleted_lines,
            before_content: f.before_content.clone(),
            after_content: f.after_content.clone(),
            before_sha: f.before_sha.clone(),
            after_sha: f.after_sha.clone(),
            unified_diff: f.unified_diff.clone(),
            omitted_reason: f.omitted_reason.clone(),
        })
        .collect();
    let bundled = build_review_file_bundles(&files);
    render_review_bundles_md(&bundled.bundles, &bundled.skipped)
}

async fn delete_prefixes_with_retry(
    artifacts: &krakozhia_artifacts::ArtifactStore,
    prefixes: Vec<String>,
) {
    for prefix in prefixes {
        for attempt in 1..=DELETE_PREFIX_ATTEMPTS {
            match artifacts.delete_prefix(&prefix).await {
                Ok(_) => break,
                Err(err) if attempt == DELETE_PREFIX_ATTEMPTS => {
                    tracing::warn!(prefix, error = %err, "failed to delete RustFS prefix");
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(100 * attempt as u64)).await;
                }
            }
        }
    }
}
