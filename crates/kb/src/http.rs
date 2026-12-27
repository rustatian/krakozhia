//! Axum HTTP router serving stateless `/mcp`, `/healthz`, and `/metrics`.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use krakozhia_protocol::kb::{KB_REVIEW_SYNC_PATH, KbReviewSyncPayload};
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{NotForContentType, Predicate as _, SizeAbove};
use tower_http::decompression::RequestDecompressionLayer;
use tower_http::limit::RequestBodyLimitLayer;

use crate::embedder::GeminiEmbedder;
use crate::mcp::streamable_http_service;
use crate::metrics::{MetricsRegistry, PROMETHEUS_CONTENT_TYPE};
use crate::{Store, StoreError};

/// Maximum HTTP request body size accepted by `krakozhia-kb` (4 MiB).
pub(crate) const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    database: String,
}

#[derive(Serialize)]
struct ErrorResponse<'a> {
    error: &'a str,
}

/// Shared dependencies injected into HTTP and MCP handlers.
#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub metrics: Arc<MetricsRegistry>,
    pub embedder: Arc<GeminiEmbedder>,
    pub version: String,
}

/// Builds the HTTP router wired to `mcp_shutdown` for clean MCP task shutdown.
pub fn build_router_with_shutdown(state: AppState, mcp_shutdown: CancellationToken) -> Router {
    let mcp_service = streamable_http_service(state.clone(), mcp_shutdown);
    let compression_predicate = SizeAbove::new(1024).and(NotForContentType::IMAGES);

    Router::new()
        .route("/healthz", get(handle_healthz))
        .route("/metrics", get(handle_metrics))
        .route(KB_REVIEW_SYNC_PATH, post(handle_sync_review))
        .route_service("/mcp", mcp_service)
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
    let database = match tokio::time::timeout(Duration::from_secs(3), state.store.ping()).await {
        Ok(Ok(())) => {
            return (
                StatusCode::OK,
                Json(HealthResponse {
                    status: "ok",
                    database: "ok".to_string(),
                }),
            );
        }
        Ok(Err(err)) => err.to_string(),
        Err(_) => "database ping timed out".to_string(),
    };
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(HealthResponse {
            status: "unavailable",
            database,
        }),
    )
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

async fn handle_sync_review(
    State(state): State<AppState>,
    Json(payload): Json<KbReviewSyncPayload>,
) -> Response {
    match crate::sync_review(&state.store, &state.embedder, &payload).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = match err {
                StoreError::InvalidArgument(_) => StatusCode::BAD_REQUEST,
                StoreError::NotFound(_) => StatusCode::NOT_FOUND,
                StoreError::Database(_) | StoreError::Other(_) => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (
                status,
                Json(ErrorResponse {
                    error: err.client_message(),
                }),
            )
                .into_response()
        }
    }
}
