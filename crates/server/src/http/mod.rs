//! Axum HTTP router, shared application state, error responses, and operational endpoints.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, MatchedPath, Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use krakozhia_api::error::{ApiError, ErrorEnvelope, validate_review_id};
use krakozhia_api::events::{ReviewEvent, WorkspaceActivityItem, WorkspaceDeltaChange};
use krakozhia_api::types::{
    HealthResponse, MAX_HTTP_BODY_BYTES, ReviewAuditDetailResponse, ReviewAuditStatus, ServerMeta,
};
use krakozhia_api::url::encode_path_segment;
use tokio_util::sync::CancellationToken;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{NotForContentType, Predicate as _, SizeAbove};
use tower_http::decompression::RequestDecompressionLayer;
use tower_http::limit::RequestBodyLimitLayer;

use crate::events::EventHub;
use crate::kb::embedder::GeminiEmbedder;
use crate::mcp::streamable_http_service;
use crate::metrics::{MetricsRegistry, PROMETHEUS_CONTENT_TYPE};
use crate::reviewwf::client::WorkflowLauncher;
use crate::store::{Store, StoreError, format_review_url};

pub mod audits;
pub mod kb;
pub mod reviews;
pub mod skills;

/// Shared server dependencies injected into HTTP handlers and MCP tools.
#[derive(Clone)]
pub struct AppState {
    /// PostgreSQL store handle.
    pub store: Store,
    /// In-memory review and workspace SSE hub.
    pub hub: Arc<EventHub>,
    /// Prometheus HTTP request counter registry.
    pub metrics: Arc<MetricsRegistry>,
    /// Gemini Embedding 2 client for knowledge base indexing and search.
    pub embedder: Arc<GeminiEmbedder>,
    /// Optional Temporal workflow launcher (`None` disables audit execution).
    pub launcher: Option<Arc<dyn WorkflowLauncher>>,
    /// Server build version string.
    pub version: String,
    /// Normalized canonical public base URL.
    pub public_url: String,
    /// Optional Temporal Web UI base URL.
    pub temporal_ui_url: String,
    /// Temporal namespace used to format workflow history links.
    pub temporal_namespace: String,
}

impl AppState {
    /// Formats a Temporal Web UI link for one workflow execution when `temporal_ui_url` is set.
    pub fn workflow_url(&self, workflow_id: &str, run_id: &str) -> String {
        let base = self.temporal_ui_url.trim().trim_end_matches('/');
        let wf = workflow_id.trim();
        if base.is_empty() || wf.is_empty() {
            return String::new();
        }
        let ns = if self.temporal_namespace.trim().is_empty() {
            "default"
        } else {
            self.temporal_namespace.trim()
        };
        let ns_enc = encode_path_segment(ns);
        let wf_enc = encode_path_segment(wf);
        let rid = run_id.trim();
        if rid.is_empty() {
            format!("{base}/namespaces/{ns_enc}/workflows/{wf_enc}")
        } else {
            format!(
                "{base}/namespaces/{ns_enc}/workflows/{wf_enc}/{}/history",
                encode_path_segment(rid)
            )
        }
    }

    /// Attaches `workflow_url` to an audit detail response.
    pub fn attach_workflow_url(
        &self,
        mut detail: ReviewAuditDetailResponse,
    ) -> ReviewAuditDetailResponse {
        detail.workflow_url =
            self.workflow_url(&detail.audit.workflow_id, &detail.audit.workflow_run_id);
        detail
    }

    /// Cancels active audits in PostgreSQL and requests Temporal workflow cancellation.
    /// When `before_revision` is `Some`, preserves `fixes_approved` audits so fixes can land on the new revision.
    pub async fn cancel_active_audits(
        &self,
        review_id: &str,
        before_revision: Option<i32>,
        exclude_audit_id: Option<&str>,
        reason: &str,
    ) -> bool {
        let active = match self
            .store
            .list_active_audits_for_review(review_id, before_revision)
            .await
        {
            Ok(list) => list,
            Err(err) => {
                tracing::warn!(review_id, error = %err, "failed to list active audits for cancellation");
                return false;
            }
        };

        let mut cancelled_any = false;
        for audit in active {
            if exclude_audit_id == Some(audit.id.as_str()) {
                continue;
            }
            if before_revision.is_some() && audit.status == ReviewAuditStatus::FixesApproved {
                continue;
            }
            match self
                .store
                .cancel_audit_in_db(&audit.review_id, &audit.id, reason)
                .await
            {
                Ok(detail) => {
                    cancelled_any = true;
                    let ev = ReviewEvent {
                        event: "audit.updated".to_string(),
                        review_id: detail.audit.review_id.clone(),
                        revision: detail.audit.revision,
                        status: String::new(),
                        audit_id: detail.audit.id.clone(),
                        audit_status: audit_status_label(detail.audit.status).to_string(),
                        finding_id: 0,
                        agent_status: None,
                        watchers: 0,
                        audit_detail: None,
                        review_summary: None,
                    };
                    self.publish_audit_event(ev, Some(detail), true, "").await;
                    self.cancel_audit_workflows_best_effort(&audit.id).await;
                }
                Err(err) => {
                    tracing::warn!(review_id, audit_id = %audit.id, error = %err, "failed to cancel audit in store");
                }
            }
        }
        cancelled_any
    }

    /// Requests best-effort Temporal cancellation for one audit execution.
    pub async fn cancel_audit_workflows_best_effort(&self, audit_id: &str) {
        let Some(launcher) = &self.launcher else {
            return;
        };
        if let Err(err) = launcher.cancel_audit_workflows(audit_id).await {
            tracing::warn!(audit_id, error = %err, "failed to cancel temporal audit workflows");
        }
    }

    /// Publishes an audit event to the review room and optional workspace delta stream.
    pub async fn publish_audit_event(
        &self,
        mut ev: ReviewEvent,
        detail: Option<ReviewAuditDetailResponse>,
        skip_workspace: bool,
        activity_text: &str,
    ) {
        if let Some(d) = detail {
            ev.audit_detail = Some(Box::new(self.attach_workflow_url(d)));
        } else if !ev.review_id.is_empty()
            && !ev.audit_id.is_empty()
            && self.hub.has_review_subscribers(&ev.review_id)
            && let Ok(fetched) = self
                .store
                .get_audit_detail(&ev.review_id, &ev.audit_id)
                .await
        {
            ev.audit_detail = Some(Box::new(self.attach_workflow_url(fetched)));
        }

        let review_id = ev.review_id.clone();
        let action = if ev.audit_status.is_empty() {
            ev.event.clone()
        } else {
            ev.audit_status.clone()
        };
        self.hub.publish_review_event(ev);

        if skip_workspace {
            return;
        }
        let mut activity = None;
        if !activity_text.is_empty() {
            let (project, title) = match self.store.review_summary(&review_id).await {
                Ok(summary) => (summary.review.project, summary.review.title),
                Err(_) => (String::new(), review_id.clone()),
            };
            activity = Some(WorkspaceActivityItem {
                seq: 0,
                kind: krakozhia_api::events::WorkspaceActivityKind::Audit,
                action,
                project,
                target_id: review_id.clone(),
                title,
                detail: activity_text.to_string(),
                occurred_at: Some(chrono::Utc::now()),
            });
        }
        self.publish_workspace_review_refresh(&review_id, false, activity)
            .await;
    }

    /// Refreshes a review summary, project counts, optional stats, and optional activity on workspace streams.
    pub async fn publish_workspace_review_refresh(
        &self,
        review_id: &str,
        affects_stats: bool,
        activity: Option<WorkspaceActivityItem>,
    ) {
        if let Ok(mut summary) = self.store.review_summary(review_id).await {
            summary.url = format_review_url(&self.public_url, &summary.review.id);
            self.hub
                .publish_workspace_delta(WorkspaceDeltaChange::ReviewUpserted(Box::new(summary)));
        }
        if let Ok(snapshot) = self.store.workspace_snapshot(1, 1).await {
            self.hub
                .publish_workspace_delta(WorkspaceDeltaChange::ProjectsUpdated(snapshot.projects));
            if affects_stats {
                self.hub
                    .publish_workspace_delta(WorkspaceDeltaChange::StatsUpdated(snapshot.stats));
            }
        }
        if let Some(item) = activity {
            self.hub
                .publish_workspace_delta(WorkspaceDeltaChange::ActivityAppended(item));
        }
    }
}

/// Wrapper converting structured `ApiError` values into JSON HTTP responses.
#[derive(Debug)]
pub struct HttpError(pub ApiError);

impl From<ApiError> for HttpError {
    fn from(err: ApiError) -> Self {
        Self(err)
    }
}

impl From<StoreError> for HttpError {
    fn from(err: StoreError) -> Self {
        Self(err.to_api_error())
    }
}

impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.0.code.http_status())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(ErrorEnvelope { error: self.0 })).into_response()
    }
}

/// Builds the complete HTTP router for REST endpoints, SSE streams, metrics, and stateless `/mcp`.
pub fn build_router(state: AppState) -> Router {
    build_router_with_shutdown(state, CancellationToken::new())
}

/// Builds the complete HTTP router wired to `mcp_shutdown` for clean MCP task shutdown.
pub fn build_router_with_shutdown(state: AppState, mcp_shutdown: CancellationToken) -> Router {
    let mcp_service = streamable_http_service(state.clone(), mcp_shutdown);

    let compression_predicate = SizeAbove::new(32)
        .and(NotForContentType::IMAGES)
        .and(NotForContentType::SSE);

    Router::new()
        .route("/healthz", get(handle_healthz))
        .route("/metrics", get(handle_metrics))
        .route("/reviews/{id}", get(handle_review_hint))
        .route_service("/mcp", mcp_service)
        .route("/api/v1/meta", get(handle_meta))
        .route(
            "/api/v1/workspace/events",
            get(reviews::handle_workspace_events),
        )
        .route(
            "/api/v1/reviews",
            post(reviews::handle_create_review).get(reviews::handle_list_reviews),
        )
        .route(
            "/api/v1/reviews/{id}",
            get(reviews::handle_get_review).delete(reviews::handle_delete_review),
        )
        .route(
            "/api/v1/reviews/{id}/status",
            patch(reviews::handle_update_review_status),
        )
        .route(
            "/api/v1/reviews/{id}/revisions",
            post(reviews::handle_add_revision),
        )
        .route(
            "/api/v1/reviews/{id}/events",
            get(reviews::handle_review_events),
        )
        .route(
            "/api/v1/reviews/{id}/audits",
            get(audits::handle_list_audits).post(audits::handle_start_audit),
        )
        .route(
            "/api/v1/reviews/{id}/findings/stage",
            post(audits::handle_stage_confirmed_findings),
        )
        .route(
            "/api/v1/reviews/{id}/fix-plan",
            post(audits::handle_submit_fix_plan),
        )
        .route("/api/v1/audits/{audit_id}", get(audits::handle_get_audit))
        .route(
            "/api/v1/audits/{audit_id}/context",
            get(audits::handle_get_audit_context),
        )
        .route(
            "/api/v1/audits/{audit_id}/cancel",
            post(audits::handle_cancel_audit),
        )
        .route(
            "/api/v1/audits/{audit_id}/prompts",
            get(audits::handle_get_audit_prompts).post(audits::handle_record_audit_prompt),
        )
        .route(
            "/api/v1/audits/{audit_id}/runs/{node_key}",
            patch(audits::handle_update_audit_run),
        )
        .route(
            "/api/v1/audits/{audit_id}/runs/{node_key}/complete",
            post(audits::handle_complete_audit_run),
        )
        .route(
            "/api/v1/audits/{audit_id}/runs/{node_key}/fail",
            post(audits::handle_fail_audit_run),
        )
        .route(
            "/api/v1/audits/{audit_id}/runs/{node_key}/retry",
            post(audits::handle_retry_audit_node),
        )
        .route(
            "/api/v1/audits/{audit_id}/finalize",
            post(audits::handle_finalize_audit),
        )
        .route(
            "/api/v1/findings/{finding_id}/decision",
            patch(audits::handle_set_finding_decision),
        )
        .route("/api/v1/skills", get(skills::handle_list_skills))
        .route(
            "/api/v1/skills/{name}",
            get(skills::handle_get_skill)
                .put(skills::handle_upsert_skill)
                .delete(skills::handle_delete_skill),
        )
        .route(
            "/api/v1/kb/projects",
            get(kb::handle_list_projects).post(kb::handle_upsert_project),
        )
        .route(
            "/api/v1/kb/projects/{slug}",
            get(kb::handle_get_project)
                .patch(kb::handle_patch_project)
                .delete(kb::handle_delete_project),
        )
        .route(
            "/api/v1/kb/docs",
            get(kb::handle_list_docs).post(kb::handle_save_doc),
        )
        .route(
            "/api/v1/kb/docs/{id}",
            get(kb::handle_get_doc).delete(kb::handle_delete_doc),
        )
        .route("/api/v1/kb/search", get(kb::handle_search))
        .route(
            "/api/v1/kb/benchmarks",
            get(kb::handle_list_benchmarks).post(kb::handle_record_benchmark),
        )
        .route(
            "/api/v1/kb/benchmarks/compare",
            get(kb::handle_compare_benchmarks),
        )
        .layer(DefaultBodyLimit::max(MAX_HTTP_BODY_BYTES))
        .layer(RequestBodyLimitLayer::new(MAX_HTTP_BODY_BYTES))
        .layer(RequestDecompressionLayer::new().gzip(true))
        .layer(RequestBodyLimitLayer::new(MAX_HTTP_BODY_BYTES))
        .layer(
            CompressionLayer::new()
                .gzip(true)
                .compress_when(compression_predicate),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            metrics_middleware,
        ))
        .with_state(state)
}

async fn metrics_middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or_else(|| "unmatched".to_string(), |p| p.as_str().to_string());
    let response = next.run(req).await;
    state.metrics.inc_http(&route, response.status().as_u16());
    response
}

async fn handle_healthz(State(state): State<AppState>) -> (StatusCode, Json<HealthResponse>) {
    match tokio::time::timeout(Duration::from_secs(3), state.store.ping()).await {
        Ok(Ok(())) => (
            StatusCode::OK,
            Json(HealthResponse {
                status: "ok".to_string(),
                database: "ok".to_string(),
            }),
        ),
        Ok(Err(err)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(HealthResponse {
                status: "unavailable".to_string(),
                database: err.to_string(),
            }),
        ),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(HealthResponse {
                status: "unavailable".to_string(),
                database: "database ping timed out".to_string(),
            }),
        ),
    }
}

async fn handle_metrics(State(state): State<AppState>) -> Response {
    let body = state.metrics.render(&state.store).await;
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(PROMETHEUS_CONTENT_TYPE),
        )],
        body,
    )
        .into_response()
}

async fn handle_review_hint(Path(id): Path<String>) -> Response {
    let headers = [
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        ),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
    ];
    if validate_review_id(&id).is_err() {
        return (StatusCode::BAD_REQUEST, headers, "invalid review id\n").into_response();
    }
    (
        StatusCode::OK,
        headers,
        format!("Open this review in Rex: ktui {id}\n"),
    )
        .into_response()
}

async fn handle_meta(State(state): State<AppState>) -> Json<ServerMeta> {
    let (database_status, stats) =
        match tokio::time::timeout(Duration::from_secs(3), state.store.ping()).await {
            Ok(Ok(())) => {
                let stats = tokio::time::timeout(Duration::from_secs(3), state.store.stats())
                    .await
                    .ok()
                    .and_then(Result::ok);
                ("ok".to_string(), stats)
            }
            Ok(Err(err)) => (err.to_string(), None),
            Err(_) => ("database ping timed out".to_string(), None),
        };
    Json(ServerMeta {
        version: state.version,
        public_url: state.public_url,
        temporal_ui_url: state.temporal_ui_url,
        temporal_enabled: state.launcher.is_some(),
        database_status,
        stats,
    })
}

pub(crate) fn audit_status_label(status: ReviewAuditStatus) -> &'static str {
    match status {
        ReviewAuditStatus::Queued => "queued",
        ReviewAuditStatus::Reviewing => "reviewing",
        ReviewAuditStatus::AwaitingTriage => "awaiting_triage",
        ReviewAuditStatus::AwaitingHuman => "awaiting_human",
        ReviewAuditStatus::FixesApproved => "fixes_approved",
        ReviewAuditStatus::Completed => "completed",
        ReviewAuditStatus::Failed => "failed",
        ReviewAuditStatus::Cancelled => "cancelled",
    }
}
