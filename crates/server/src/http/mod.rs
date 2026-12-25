//! Axum HTTP router serving KB endpoints, stateless `/mcp`, `/healthz`, and `/metrics`.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, MatchedPath, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use krakozhia_protocol::error::{ApiError, ErrorEnvelope};
use krakozhia_protocol::review::{HealthResponse, MAX_HTTP_BODY_BYTES};
use tokio_util::sync::CancellationToken;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{NotForContentType, Predicate as _, SizeAbove};
use tower_http::decompression::RequestDecompressionLayer;
use tower_http::limit::RequestBodyLimitLayer;

use crate::kb::embedder::GeminiEmbedder;
use crate::mcp::streamable_http_service;
use crate::metrics::{MetricsRegistry, PROMETHEUS_CONTENT_TYPE};
use crate::{Store, StoreError};

pub mod kb;

/// Shared server dependencies injected into KB HTTP handlers and MCP tools.
#[derive(Clone)]
pub struct AppState {
    /// PostgreSQL store handle for the 4 KB tables.
    pub store: Store,
    /// Prometheus HTTP request counter registry.
    pub metrics: Arc<MetricsRegistry>,
    /// Gemini Embedding 2 client for knowledge base indexing and search.
    pub embedder: Arc<GeminiEmbedder>,
    /// Server build version string.
    pub version: String,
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

/// Builds the complete HTTP router for KB endpoints, `/mcp`, `/healthz`, and `/metrics`.
pub fn build_router(state: AppState) -> Router {
    build_router_with_shutdown(state, CancellationToken::new())
}

/// Builds the complete HTTP router wired to `mcp_shutdown` for clean MCP task shutdown.
pub fn build_router_with_shutdown(state: AppState, mcp_shutdown: CancellationToken) -> Router {
    let mcp_service = streamable_http_service(state.clone(), mcp_shutdown);
    let compression_predicate = SizeAbove::new(32).and(NotForContentType::IMAGES);

    Router::new()
        .route("/healthz", get(handle_healthz))
        .route("/metrics", get(handle_metrics))
        .route_service("/mcp", mcp_service)
        .route(
            "/api/v1/kb/projects",
            get(kb::handle_list_projects).post(kb::handle_upsert_project),
        )
        .route(
            "/api/v1/kb/projects/{slug}",
            delete(kb::handle_delete_project),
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
