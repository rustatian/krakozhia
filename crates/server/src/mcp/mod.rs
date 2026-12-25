//! Stateless `rmcp 3.17.0` Streamable HTTP MCP server exposing 8 knowledge base tools.

use std::sync::Arc;

use krakozhia_protocol::kb::{
    GetKbDocRequest, KbSearchRequest, ListKbDocsRequest, ListKbProjectsRequest,
    QueryKbBenchmarksRequest, RecordKbBenchmarkRequest, SaveKbDocRequest, UpsertKbProjectRequest,
};
use krakozhia_protocol::review::MAX_HTTP_BODY_BYTES;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData as McpError, ServerHandler, tool, tool_handler, tool_router};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::StoreError;
use crate::http::AppState;

mod kb_tools;

/// MCP server handler exposing 8 knowledge base tools.
#[derive(Clone)]
pub struct KbMcpServer {
    state: AppState,
    tool_router: ToolRouter<Self>,
}

impl KbMcpServer {
    /// Builds a new MCP handler backed by `state`.
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            tool_router: Self::tool_router(),
        }
    }
}

/// Builds a stateless `rmcp 3.17.0` Streamable HTTP service mounted at `/mcp`.
pub fn streamable_http_service(
    state: AppState,
    cancellation_token: CancellationToken,
) -> StreamableHttpService<KbMcpServer, NeverSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .disable_allowed_hosts()
        .with_max_request_body_bytes(MAX_HTTP_BODY_BYTES)
        .with_cancellation_token(cancellation_token);
    StreamableHttpService::new(
        move || Ok(KbMcpServer::new(state.clone())),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

#[tool_router]
impl KbMcpServer {
    #[tool(
        name = "kb_list_projects",
        description = "List knowledge base projects, optionally filtered by parent_slug."
    )]
    async fn kb_list_projects(
        &self,
        Parameters(req): Parameters<ListKbProjectsRequest>,
    ) -> Result<CallToolResult, McpError> {
        kb_tools::list_projects(&self.state, req).await
    }

    #[tool(
        name = "kb_upsert_project",
        description = "Create or update a knowledge base project with optional parent_slug hierarchy."
    )]
    async fn kb_upsert_project(
        &self,
        Parameters(req): Parameters<UpsertKbProjectRequest>,
    ) -> Result<CallToolResult, McpError> {
        kb_tools::upsert_project(&self.state, req).await
    }

    #[tool(
        name = "kb_save_doc",
        description = "Save a knowledge base Markdown document or note. Reuses existing embeddings when content is unchanged, or falls back to lexical indexing when embeddings are unavailable."
    )]
    async fn kb_save_doc(
        &self,
        Parameters(req): Parameters<SaveKbDocRequest>,
    ) -> Result<CallToolResult, McpError> {
        kb_tools::save_doc(&self.state, req).await
    }

    #[tool(
        name = "kb_get_doc",
        description = "Fetch one knowledge base document by id, or by project_slug and source_ref."
    )]
    async fn kb_get_doc(
        &self,
        Parameters(req): Parameters<GetKbDocRequest>,
    ) -> Result<CallToolResult, McpError> {
        kb_tools::get_doc(&self.state, req).await
    }

    #[tool(
        name = "kb_list_docs",
        description = "List knowledge base document summaries with optional project hierarchy, source_ref, kind, and tag filters."
    )]
    async fn kb_list_docs(
        &self,
        Parameters(req): Parameters<ListKbDocsRequest>,
    ) -> Result<CallToolResult, McpError> {
        kb_tools::list_docs(&self.state, req).await
    }

    #[tool(
        name = "kb_search",
        description = "Search knowledge base chunks using hybrid vector and lexical ranking, with automatic lexical fallback when embeddings are unavailable."
    )]
    async fn kb_search(
        &self,
        Parameters(req): Parameters<KbSearchRequest>,
    ) -> Result<CallToolResult, McpError> {
        kb_tools::search(&self.state, req).await
    }

    #[tool(
        name = "kb_record_benchmark",
        description = "Record a benchmark run with structured metrics_json, optional params_json, commit metadata, and notes."
    )]
    async fn kb_record_benchmark(
        &self,
        Parameters(req): Parameters<RecordKbBenchmarkRequest>,
    ) -> Result<CallToolResult, McpError> {
        kb_tools::record_benchmark(&self.state, req).await
    }

    #[tool(
        name = "kb_query_benchmarks",
        description = "Query benchmark runs for a project and optionally compute metric deltas against a baseline_id or baseline_commit_sha."
    )]
    async fn kb_query_benchmarks(
        &self,
        Parameters(req): Parameters<QueryKbBenchmarksRequest>,
    ) -> Result<CallToolResult, McpError> {
        kb_tools::query_benchmarks(&self.state, req).await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for KbMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("krakozhia", self.state.version.clone()))
    }
}

pub(super) fn structured_ok<T: Serialize>(value: &T) -> Result<CallToolResult, McpError> {
    let json = serde_json::to_value(value).map_err(|err| {
        McpError::internal_error(format!("failed to serialize tool response: {err}"), None)
    })?;
    Ok(CallToolResult::structured(json))
}

pub(super) fn tool_error(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.into())])
}

pub(super) fn store_tool_error(err: StoreError) -> CallToolResult {
    tool_error(err.to_api_error().message)
}
