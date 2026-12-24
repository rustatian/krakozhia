//! HTTP handlers for reviews, revisions, unified diff hunk parsing, and SSE event streams.

use std::convert::Infallible;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use futures::Stream;
use futures_util::StreamExt as _;
use futures_util::stream;
use krakozhia_api::error::{ApiError, validate_review_id};
use krakozhia_api::events::{
    ReviewEvent, ReviewInitialState, StreamRole, WorkspaceActivityItem, WorkspaceActivityKind,
    WorkspaceDeltaChange,
};
use krakozhia_api::types::{
    AddRevisionRequest, CreateReviewRequest, CreateReviewResponse, DiffHunk, FileChangeType,
    ReviewDetail, ReviewFileManifest, ReviewFindingSide, ReviewStatus, ReviewSummary,
    SaveReviewNotesRequest, SaveReviewNotesResponse, UpdateReviewStatusRequest,
};
use serde::Deserialize;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use super::{AppState, HttpError};
use crate::events::AgentPresenceGuard;
use crate::store::format_review_url;

const DEFAULT_WORKSPACE_REVIEWS_LIMIT: i64 = 50;
const DEFAULT_WORKSPACE_ACTIVITY_LIMIT: i64 = 50;
const SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

/// Query parameters for `GET /api/v1/reviews`.
#[derive(Debug, Default, Deserialize)]
pub struct ListReviewsQuery {
    /// Optional project filter.
    pub project: Option<String>,
    /// Optional lifecycle status filter.
    pub status: Option<ReviewStatus>,
    /// Maximum rows to return (default 50).
    pub limit: Option<i64>,
}

/// Query parameters for `GET /api/v1/reviews/{id}`.
#[derive(Debug, Default, Deserialize)]
pub struct GetReviewQuery {
    /// Optional revision number (`0` or omitted returns the latest ready revision).
    pub revision: Option<i32>,
    /// Include full before/after file bodies when true (default true).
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

/// Handles `POST /api/v1/reviews`.
pub async fn handle_create_review(
    State(state): State<AppState>,
    Json(req): Json<CreateReviewRequest>,
) -> Result<(StatusCode, Json<CreateReviewResponse>), HttpError> {
    let detail = state.store.create_review(&req).await?;
    let resp = build_create_response(&state.public_url, &detail);
    let activity = WorkspaceActivityItem {
        seq: 0,
        kind: WorkspaceActivityKind::Review,
        action: "created".to_string(),
        project: detail.review.project.clone(),
        target_id: detail.review.id.clone(),
        title: detail.review.title.clone(),
        detail: format!(
            "rev {} - {}",
            detail.revision.revision,
            review_status_label(detail.review.status)
        ),
        occurred_at: Some(Utc::now()),
    };
    state
        .publish_workspace_review_refresh(&detail.review.id, true, Some(activity))
        .await;
    Ok((StatusCode::CREATED, Json(resp)))
}

/// Handles `GET /api/v1/reviews`.
pub async fn handle_list_reviews(
    State(state): State<AppState>,
    Query(query): Query<ListReviewsQuery>,
) -> Result<Json<Vec<ReviewSummary>>, HttpError> {
    let limit = query.limit.unwrap_or(50);
    let mut rows = state
        .store
        .list_reviews(query.project.as_deref(), query.status, limit)
        .await?;
    for row in &mut rows {
        row.url = format_review_url(&state.public_url, &row.review.id);
    }
    Ok(Json(rows))
}

/// Handles `GET /api/v1/reviews/{id}`.
pub async fn handle_get_review(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<GetReviewQuery>,
) -> Result<Json<ReviewDetail>, HttpError> {
    validate_review_id(&id)?;
    let include_files = query.include_files.unwrap_or(true);
    let mut detail = state
        .store
        .get_review(&id, query.revision, include_files)
        .await?;
    detail.url = format_review_url(&state.public_url, &detail.review.id);
    detail.temporal_ui_url = state.temporal_ui_url.clone();
    detail.agent_online = state.hub.is_agent_online(&detail.review.id);
    if let Some(audit) = detail.latest_audit.take() {
        let audit = state.attach_workflow_url(audit);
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
) -> Result<Json<krakozhia_api::types::Review>, HttpError> {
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
        state.cancel_active_audits(&id, None, reason).await;
    }

    let status_label = review_status_label(updated.status).to_string();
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
        .publish_workspace_review_refresh(&id, false, Some(activity))
        .await;
    Ok(Json(updated))
}

/// Handles `DELETE /api/v1/reviews/{id}`.
pub async fn handle_delete_review(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, HttpError> {
    validate_review_id(&id)?;
    let active_audit_ids: Vec<String> = state
        .store
        .list_active_audits_for_review(&id, None)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|audit| audit.id)
        .collect();
    let prev = state.store.review_summary(&id).await.ok();
    state.store.delete_review(&id).await?;

    for audit_id in active_audit_ids {
        state.cancel_audit_workflows_best_effort(&audit_id).await;
    }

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
    let (project, title) = match prev {
        Some(summary) => (summary.review.project, summary.review.title),
        None => (String::new(), id.clone()),
    };
    state
        .hub
        .publish_workspace_delta(WorkspaceDeltaChange::ActivityAppended(
            WorkspaceActivityItem {
                seq: 0,
                kind: WorkspaceActivityKind::Review,
                action: "deleted".to_string(),
                project,
                target_id: id,
                title,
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
    let detail = state.store.add_review_revision(&id, &req).await?;
    let reason = format!("superseded by revision {}", detail.revision.revision);
    state
        .cancel_active_audits(&id, Some(detail.revision.revision), &reason)
        .await;

    let summary = state.store.review_summary(&id).await.ok().map(|mut s| {
        s.url = format_review_url(&state.public_url, &s.review.id);
        Box::new(s)
    });
    state.hub.publish_review_event(ReviewEvent {
        event: "revision.created".to_string(),
        review_id: detail.review.id.clone(),
        revision: detail.revision.revision,
        status: review_status_label(detail.review.status).to_string(),
        audit_id: String::new(),
        audit_status: String::new(),
        finding_id: 0,
        agent_status: None,
        watchers: 0,
        audit_detail: None,
        review_summary: summary,
    });
    state
        .publish_workspace_review_refresh(&detail.review.id, false, None)
        .await;
    let resp = build_create_response(&state.public_url, &detail);
    Ok((StatusCode::CREATED, Json(resp)))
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

    let status_label = review_status_label(resp.status).to_string();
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

    // Subscribe before querying PostgreSQL so no concurrent delta is missed.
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
                        let event = Event::default().event("delta").data(payload);
                        return Some((Ok::<Event, Infallible>(event), st));
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "workspace SSE subscriber lagged");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    );

    let combined = initial_stream.chain(delta_stream);
    Ok(Sse::new(combined).keep_alive(
        KeepAlive::new()
            .interval(SSE_KEEPALIVE_INTERVAL)
            .text("keepalive"),
    ))
}

struct WorkspaceStreamState {
    rx: broadcast::Receiver<krakozhia_api::events::WorkspaceDelta>,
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

    // Subscribe before querying PostgreSQL so concurrent transitions are not lost.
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
                status: review_status_label(watch_state.status).to_string(),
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
        // Explicit guard drop releases agent presence immediately after the terminal prelude.
        drop(sub);
        let events = prelude.into_iter().map(Ok::<Event, Infallible>);
        let sse = Sse::new(stream::iter(events)).keep_alive(
            KeepAlive::new()
                .interval(SSE_KEEPALIVE_INTERVAL)
                .text("keepalive"),
        );
        return Ok(sse.into_response());
    }

    let prelude_events = prelude
        .into_iter()
        .map(Ok::<Event, Infallible>)
        .collect::<Vec<_>>();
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
                    let event = Event::default().event(ev.event).data(payload);
                    return Some((Ok::<Event, Infallible>(event), st));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "review SSE subscriber lagged");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    let combined = stream::iter(prelude_events).chain(live_stream);
    let sse = Sse::new(combined).keep_alive(
        KeepAlive::new()
            .interval(SSE_KEEPALIVE_INTERVAL)
            .text("keepalive"),
    );
    Ok(sse.into_response())
}

struct ReviewStreamState {
    rx: broadcast::Receiver<ReviewEvent>,
    // Keeps agent presence registered until the SSE stream terminates or the client drops TCP.
    _guard: Option<AgentPresenceGuard>,
    shutdown: CancellationToken,
    ignore_approved: bool,
    suppressed_rev: i32,
    done: bool,
}

fn build_create_response(public_url: &str, detail: &ReviewDetail) -> CreateReviewResponse {
    let files = detail
        .files
        .iter()
        .map(|f| {
            let hunks = if f.change_type != FileChangeType::Context && f.omitted_reason.is_empty() {
                parse_unified_diff_hunks(&f.path, &f.unified_diff)
            } else {
                Vec::new()
            };
            ReviewFileManifest {
                id: f.id,
                path: f.path.clone(),
                old_path: f.old_path.clone(),
                change_type: f.change_type,
                added_lines: f.added_lines,
                deleted_lines: f.deleted_lines,
                omitted_reason: f.omitted_reason.clone(),
                hunks,
            }
        })
        .collect();
    CreateReviewResponse {
        review_id: detail.review.id.clone(),
        project: detail.review.project.clone(),
        revision: detail.revision.revision,
        status: detail.review.status,
        url: format_review_url(public_url, &detail.review.id),
        files,
    }
}

pub(crate) fn review_status_label(status: ReviewStatus) -> &'static str {
    match status {
        ReviewStatus::Draft => "draft",
        ReviewStatus::Open => "open",
        ReviewStatus::ChangesRequested => "changes_requested",
        ReviewStatus::Approved => "approved",
        ReviewStatus::Archived => "archived",
    }
}

/// Extracts changed line spans from a unified diff string for `file_path`.
pub(crate) fn parse_unified_diff_hunks(file_path: &str, unified_diff: &str) -> Vec<DiffHunk> {
    if unified_diff.trim().is_empty() {
        return Vec::new();
    }
    let normalized = unified_diff.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut hunks = Vec::new();
    let mut idx = 0;

    while idx < lines.len() {
        let Some(header) = parse_hunk_header(lines[idx]) else {
            idx += 1;
            continue;
        };
        idx += 1;

        let mut old_line = header.old_start;
        let mut new_line = header.new_start;
        let mut old_rem = header.old_lines;
        let mut new_rem = header.new_lines;
        let mut first_added = 0;
        let mut last_added = 0;
        let mut first_deleted = 0;
        let mut last_deleted = 0;

        while idx < lines.len() && (old_rem > 0 || new_rem > 0) {
            let line = lines[idx];
            if parse_hunk_header(line).is_some() {
                break;
            }
            if line.starts_with('+') {
                if first_added == 0 {
                    first_added = new_line;
                }
                last_added = new_line;
                new_line += 1;
                new_rem -= 1;
            } else if line.starts_with('-') {
                if first_deleted == 0 {
                    first_deleted = old_line;
                }
                last_deleted = old_line;
                old_line += 1;
                old_rem -= 1;
            } else if line.starts_with('\\') {
                // No-newline markers do not consume hunk counts.
            } else if line.starts_with(' ') || line.is_empty() {
                old_line += 1;
                new_line += 1;
                old_rem -= 1;
                new_rem -= 1;
            } else {
                break;
            }
            idx += 1;
        }

        if idx < lines.len() && lines[idx].starts_with('\\') {
            idx += 1;
        }

        if first_added > 0 {
            hunks.push(DiffHunk {
                file: file_path.to_string(),
                side: ReviewFindingSide::After,
                old_start: header.old_start,
                old_lines: header.old_lines,
                new_start: header.new_start,
                new_lines: header.new_lines,
                start_line: first_added,
                end_line: last_added,
            });
        } else if first_deleted > 0 {
            hunks.push(DiffHunk {
                file: file_path.to_string(),
                side: ReviewFindingSide::Before,
                old_start: header.old_start,
                old_lines: header.old_lines,
                new_start: header.new_start,
                new_lines: header.new_lines,
                start_line: first_deleted,
                end_line: last_deleted,
            });
        }
    }

    hunks
}

struct ParsedHunkHeader {
    old_start: i32,
    old_lines: i32,
    new_start: i32,
    new_lines: i32,
}

fn parse_hunk_header(line: &str) -> Option<ParsedHunkHeader> {
    let rest = line.strip_prefix("@@ ")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let mut parts = ranges.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let (old_start, old_lines) = parse_hunk_range(old_part)?;
    let (new_start, new_lines) = parse_hunk_range(new_part)?;
    Some(ParsedHunkHeader {
        old_start,
        old_lines,
        new_start,
        new_lines,
    })
}

fn parse_hunk_range(raw: &str) -> Option<(i32, i32)> {
    match raw.split_once(',') {
        Some((start_s, count_s)) => Some((start_s.parse().ok()?, count_s.parse().ok()?)),
        None => Some((raw.parse().ok()?, 1)),
    }
}
