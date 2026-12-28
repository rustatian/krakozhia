//! Stateless `rmcp` Streamable HTTP MCP server exposing 8 knowledge base tools.

use std::sync::Arc;

use krakozhia_protocol::kb::{
    GetKbDocRequest, GetKbReviewRequest, KbListDocsResponse, KbListProjectsResponse,
    KbReviewStatsRequest, KbSearchRequest, ListKbDocsRequest, ListKbProjectsRequest,
    QueryKbBenchmarksRequest, RecordKbBenchmarkRequest, SaveKbDocRequest, SearchKbReviewsRequest,
    UpsertKbProjectRequest,
};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData as McpError, ServerHandler, tool, tool_handler, tool_router};
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::StoreError;
use crate::http::{AppState, MAX_HTTP_BODY_BYTES};
use crate::store::kb::normalize_optional_trimmed;

/// MCP server handler exposing 8 knowledge base tools.
#[derive(Clone)]
pub struct KbMcpServer {
    state: AppState,
    tool_router: ToolRouter<Self>,
}

/// Builds a stateless `rmcp` Streamable HTTP service mounted at `/mcp`.
pub(crate) fn streamable_http_service(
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
        move || {
            Ok(KbMcpServer {
                state: state.clone(),
                tool_router: KbMcpServer::tool_router(),
            })
        },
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
        tool_result(
            self.state
                .store
                .list_kb_projects(req.parent_slug.as_deref())
                .await
                .map(|projects| KbListProjectsResponse { projects }),
        )
    }

    #[tool(
        name = "kb_upsert_project",
        description = "Create or update a knowledge base project with optional parent_slug hierarchy."
    )]
    async fn kb_upsert_project(
        &self,
        Parameters(req): Parameters<UpsertKbProjectRequest>,
    ) -> Result<CallToolResult, McpError> {
        tool_result(self.state.store.upsert_kb_project(&req).await)
    }

    #[tool(
        name = "kb_save_doc",
        description = "Save a knowledge base Markdown document or note. Reuses existing embeddings when content is unchanged, or falls back to lexical indexing when embeddings are unavailable."
    )]
    async fn kb_save_doc(
        &self,
        Parameters(req): Parameters<SaveKbDocRequest>,
    ) -> Result<CallToolResult, McpError> {
        tool_result(crate::save_document(&self.state.store, &self.state.embedder, &req).await)
    }

    #[tool(
        name = "kb_get_doc",
        description = "Fetch one knowledge base document by id, or by project_slug and source_ref."
    )]
    async fn kb_get_doc(
        &self,
        Parameters(req): Parameters<GetKbDocRequest>,
    ) -> Result<CallToolResult, McpError> {
        let id = normalize_optional_trimmed(req.id.as_deref());
        let project_slug = normalize_optional_trimmed(req.project_slug.as_deref());
        let source_ref = normalize_optional_trimmed(req.source_ref.as_deref());

        let res = match (id, project_slug, source_ref) {
            (Some(_), Some(_), _) | (Some(_), _, Some(_)) => {
                return Ok(tool_error(
                    "specify either id or project_slug with source_ref, not both",
                ));
            }
            (Some(raw_id), None, None) => {
                let Ok(doc_id) = Uuid::parse_str(raw_id) else {
                    return Ok(tool_error("invalid document id"));
                };
                self.state.store.get_kb_document_by_id(doc_id).await
            }
            (None, Some(project_slug), Some(source_ref)) => {
                self.state
                    .store
                    .get_kb_document_by_source_ref(project_slug, source_ref)
                    .await
            }
            (None, None, Some(_)) => {
                return Ok(tool_error(
                    "project_slug is required when fetching by source_ref",
                ));
            }
            (None, _, None) => {
                return Ok(tool_error("provide id or project_slug with source_ref"));
            }
        };
        tool_result(res)
    }

    #[tool(
        name = "kb_list_docs",
        description = "List knowledge base document summaries with optional project hierarchy, source_ref, kind, and tag filters."
    )]
    async fn kb_list_docs(
        &self,
        Parameters(req): Parameters<ListKbDocsRequest>,
    ) -> Result<CallToolResult, McpError> {
        tool_result(
            self.state
                .store
                .list_kb_documents(&req)
                .await
                .map(|documents| KbListDocsResponse { documents }),
        )
    }

    #[tool(
        name = "kb_search",
        description = "Search knowledge base chunks using hybrid vector and lexical ranking, with automatic lexical fallback when embeddings are unavailable."
    )]
    async fn kb_search(
        &self,
        Parameters(req): Parameters<KbSearchRequest>,
    ) -> Result<CallToolResult, McpError> {
        tool_result(crate::search_documents(&self.state.store, &self.state.embedder, &req).await)
    }

    #[tool(
        name = "kb_record_benchmark",
        description = "Record a benchmark run with structured metrics_json, optional params_json, commit metadata, and notes."
    )]
    async fn kb_record_benchmark(
        &self,
        Parameters(req): Parameters<RecordKbBenchmarkRequest>,
    ) -> Result<CallToolResult, McpError> {
        tool_result(self.state.store.record_kb_benchmark(&req).await)
    }

    #[tool(
        name = "kb_query_benchmarks",
        description = "Query benchmark runs for a project and optionally compute metric deltas against a baseline_id or baseline_commit_sha."
    )]
    async fn kb_query_benchmarks(
        &self,
        Parameters(req): Parameters<QueryKbBenchmarksRequest>,
    ) -> Result<CallToolResult, McpError> {
        tool_result(self.state.store.query_kb_benchmarks(&req).await)
    }

    #[tool(
        name = "kb_get_review",
        description = "Fetch the complete persisted history of a code review (revisions, audits, runs, findings, verifier notes, and disputes) by review_id."
    )]
    async fn kb_get_review(
        &self,
        Parameters(req): Parameters<GetKbReviewRequest>,
    ) -> Result<CallToolResult, McpError> {
        tool_result(self.state.store.get_kb_review(&req.review_id).await)
    }

    #[tool(
        name = "kb_search_reviews",
        description = "Search persisted review findings, verifier rejections, and dispute proofs using hybrid vector and lexical ranking with optional project, category, severity, verification_status, and node_key filters."
    )]
    async fn kb_search_reviews(
        &self,
        Parameters(req): Parameters<SearchKbReviewsRequest>,
    ) -> Result<CallToolResult, McpError> {
        tool_result(crate::search_reviews(&self.state.store, &self.state.embedder, &req).await)
    }

    #[tool(
        name = "kb_review_stats",
        description = "Compute code review resolution rate, verifier dismissal rate, dispute escape rate, and mean revisions to approval grouped by project, lens, category, and severity."
    )]
    async fn kb_review_stats(
        &self,
        Parameters(req): Parameters<KbReviewStatsRequest>,
    ) -> Result<CallToolResult, McpError> {
        tool_result(self.state.store.query_kb_review_stats(&req).await)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for KbMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("krakozhia", self.state.version.clone()))
    }
}

fn tool_result<T: Serialize>(res: Result<T, StoreError>) -> Result<CallToolResult, McpError> {
    match res {
        Ok(value) => {
            let json = serde_json::to_value(value).map_err(|err| {
                McpError::internal_error(format!("failed to serialize tool response: {err}"), None)
            })?;
            Ok(CallToolResult::structured(json))
        }
        Err(err) => Ok(tool_error(err.client_message())),
    }
}

fn tool_error(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.into())])
}
