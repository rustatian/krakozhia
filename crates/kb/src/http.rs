//! Axum HTTP router serving stateless `/mcp`, `/healthz`, and `/metrics`.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{NotForContentType, Predicate as _, SizeAbove};
use tower_http::decompression::RequestDecompressionLayer;
use tower_http::limit::RequestBodyLimitLayer;

use crate::Store;
use crate::embedder::GeminiEmbedder;
use crate::mcp::streamable_http_service;
use crate::metrics::{MetricsRegistry, PROMETHEUS_CONTENT_TYPE};

/// Maximum HTTP request body size accepted by `krakozhia-kb` (4 MiB).
pub const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Health endpoint response payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    /// Overall service health (`ok` or `unavailable`).
    pub status: String,
    /// Database health check status string.
    pub database: String,
}

/// Shared dependencies injected into KB HTTP and MCP handlers.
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

/// Builds the HTTP router wired to `mcp_shutdown` for clean MCP task shutdown.
pub fn build_router_with_shutdown(state: AppState, mcp_shutdown: CancellationToken) -> Router {
    let mcp_service = streamable_http_service(state.clone(), mcp_shutdown);
    let compression_predicate = SizeAbove::new(1024).and(NotForContentType::IMAGES);

    Router::new()
        .route("/healthz", get(handle_healthz))
        .route("/metrics", get(handle_metrics))
        .route_service("/mcp", mcp_service)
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
