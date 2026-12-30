//! Axum HTTP router serving `/healthz`, `/metrics`, workspace control routes, and `/mcp/{workspace_id}`.

use std::sync::Arc;

use axum::extract::{MatchedPath, Path as AxumPath, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::{Json, Router};
use krakozhia_artifacts::create_dir_all_private;
use krakozhia_protocol::error::validate_review_id;
use krakozhia_protocol::lsp::{
    LSP_MCP_ROUTE, LSP_PREPARE_WORKSPACE_PATH, LSP_WORKSPACE_DELETE_ROUTE,
    LspWorkspacePrepareRequest,
};
use rmcp::transport::streamable_http_server::StreamableHttpService;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{NotForContentType, Predicate as _, SizeAbove};
use tower_http::decompression::RequestDecompressionLayer;
use tower_http::limit::RequestBodyLimitLayer;

use crate::mcp::{LspMcpServer, WorkspaceId, streamable_http_service};
use crate::metrics::{MetricsRegistry, PROMETHEUS_CONTENT_TYPE};
use crate::workspace::WorkspaceManager;

/// Maximum HTTP request body size accepted by `krakozhia-lsp` (4 MiB).
pub(crate) const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    cache_dir: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_usage_pct: Option<u64>,
}

#[derive(Serialize)]
struct ErrorResponse<'a> {
    error: &'a str,
}

#[derive(Clone)]
struct AppState {
    manager: WorkspaceManager,
    metrics: Arc<MetricsRegistry>,
    mcp_service: StreamableHttpService<LspMcpServer, NeverSessionManager>,
}

impl AppState {
    fn new(
        manager: WorkspaceManager,
        metrics: Arc<MetricsRegistry>,
        version: String,
        mcp_shutdown: CancellationToken,
    ) -> Self {
        let mcp_service =
            streamable_http_service(manager.clone(), Arc::clone(&metrics), version, mcp_shutdown);
        Self {
            manager,
            metrics,
            mcp_service,
        }
    }
}

/// Builds the HTTP router wired to `mcp_shutdown` for clean MCP task shutdown.
pub fn build_router_with_shutdown(
    manager: WorkspaceManager,
    metrics: Arc<MetricsRegistry>,
    version: String,
    mcp_shutdown: CancellationToken,
) -> Router {
    let state = AppState::new(manager, metrics, version, mcp_shutdown);
    let compression_predicate = SizeAbove::new(1024).and(NotForContentType::IMAGES);

    Router::new()
        .route("/healthz", get(handle_healthz))
        .route("/metrics", get(handle_metrics))
        .route(LSP_PREPARE_WORKSPACE_PATH, post(handle_prepare_workspace))
        .route(LSP_WORKSPACE_DELETE_ROUTE, delete(handle_delete_workspace))
        .route(LSP_MCP_ROUTE, any(handle_mcp))
        // Enforce the body size limit before and after gzip decompression.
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
    let matched = req.extensions().get::<MatchedPath>().cloned();
    let response = next.run(req).await;
    let route = matched.as_ref().map_or("unmatched", MatchedPath::as_str);
    state.metrics.inc_http(route, response.status().as_u16());
    response
}

async fn handle_healthz(State(state): State<AppState>) -> (StatusCode, Json<HealthResponse>) {
    let cache_dir = state.manager.config().cache_dir.clone();
    let writable = tokio::task::spawn_blocking(move || {
        create_dir_all_private(&cache_dir).is_ok() && is_dir_writable(&cache_dir)
    })
    .await
    .unwrap_or(false);
    let disk_usage_pct = state.manager.cache_disk_usage_pct().await;
    if writable {
        (
            StatusCode::OK,
            Json(HealthResponse {
                status: "ok",
                cache_dir: "ok",
                disk_usage_pct,
            }),
        )
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(HealthResponse {
                status: "unavailable",
                cache_dir: "unavailable",
                disk_usage_pct,
            }),
        )
    }
}

async fn handle_metrics(State(state): State<AppState>) -> Response {
    let counts = state.manager.runtime_counts().await;
    let body = state
        .metrics
        .render(counts.active_workspaces, counts.running_servers);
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

async fn handle_prepare_workspace(
    State(state): State<AppState>,
    Json(req): Json<LspWorkspacePrepareRequest>,
) -> Response {
    match state.manager.prepare(req).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            state.metrics.inc_prepare("error");
            (
                err.http_status(),
                Json(ErrorResponse {
                    error: err.client_message(),
                }),
            )
                .into_response()
        }
    }
}

async fn handle_delete_workspace(
    State(state): State<AppState>,
    AxumPath(review_id): AxumPath<String>,
) -> Response {
    match state.manager.delete(&review_id).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => (
            err.http_status(),
            Json(ErrorResponse {
                error: err.client_message(),
            }),
        )
            .into_response(),
    }
}

async fn handle_mcp(
    State(state): State<AppState>,
    AxumPath(workspace_id): AxumPath<String>,
    mut req: Request,
) -> Response {
    if let Err(err) = validate_review_id(&workspace_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: &err.message,
            }),
        )
            .into_response();
    }
    req.extensions_mut().insert(WorkspaceId(workspace_id));
    state.mcp_service.handle(req).await.into_response()
}

#[cfg(unix)]
fn is_dir_writable(path: &std::path::Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if !path.is_dir() {
        return false;
    }
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // Safety: c_path is NUL-terminated; access checks real UID permissions and EROFS.
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

#[cfg(not(unix))]
fn is_dir_writable(path: &std::path::Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_dir() && !meta.permissions().readonly())
}
