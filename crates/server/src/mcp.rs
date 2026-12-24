//! Stateless `rmcp 3.17.0` Streamable HTTP MCP server exposing 5 review and 8 knowledge base tools.

use std::sync::Arc;

use krakozhia_api::kb::{
    GetKbDocRequest, KbListDocsResponse, KbListProjectsResponse, KbSearchRequest,
    ListKbDocsRequest, ListKbProjectsRequest, QueryKbBenchmarksRequest, RecordKbBenchmarkRequest,
    SaveKbDocRequest, UpsertKbProjectRequest,
};
use krakozhia_api::types::{
    FileChangeType, GetReviewFindingsRequest, GetReviewRequest, MAX_HTTP_BODY_BYTES,
    MarkFindingsFixedRequest, McpGetReviewResponse, McpReviewFileStats, ReviewAuditStatus,
    SaveReviewNotesRequest, TriageFindingsRequest,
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

use crate::events::{AuditPublisher as _, audit_event, audit_status_label};
use crate::http::AppState;
use crate::http::reviews::{parse_unified_diff_hunks, save_review_notes_and_notify};
use crate::store::{StoreError, format_review_url};

/// MCP server handler exposing 5 code review tools and 8 knowledge base tools.
#[derive(Clone)]
pub struct ReviewMcpServer {
    state: AppState,
    tool_router: ToolRouter<Self>,
}

impl ReviewMcpServer {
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
) -> StreamableHttpService<ReviewMcpServer, NeverSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .disable_allowed_hosts()
        .with_max_request_body_bytes(MAX_HTTP_BODY_BYTES)
        .with_cancellation_token(cancellation_token);
    StreamableHttpService::new(
        move || Ok(ReviewMcpServer::new(state.clone())),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

#[tool_router]
impl ReviewMcpServer {
    #[tool(
        name = "save_review_notes",
        description = "Publish a design-doc style review overview (optional inline Markdown in design_doc_md, structured Markdown in summary_md with headings, tables, code snippets, and fenced mermaid flowchart/sequence diagrams), optional step summary, and optional structured diagram to mark a review revision ready. Promoting Revision 1 starts a full multi-agent audit and promoting Revision 2+ starts a delta audit against the latest audited prior revision when one exists (when Temporal is configured); set skip_audit to true to opt out. Set step_summary_md on revision 2+ to explain Rev N-1 -> Rev N."
    )]
    async fn save_review_notes(
        &self,
        Parameters(req): Parameters<SaveReviewNotesRequest>,
    ) -> Result<CallToolResult, McpError> {
        match save_review_notes_and_notify(&self.state, &req).await {
            Ok(resp) => structured_ok(&resp),
            Err(err) => Ok(tool_error(err.0.message)),
        }
    }

    #[tool(
        name = "get_review",
        description = "Fetch a code review's metadata, revision summary, file stats and hunks, and clickable URL."
    )]
    async fn get_review(
        &self,
        Parameters(req): Parameters<GetReviewRequest>,
    ) -> Result<CallToolResult, McpError> {
        if req.revision < 0 {
            return Ok(tool_error("revision must be non-negative"));
        }
        let rev = (req.revision > 0).then_some(req.revision);
        let detail = match self.state.store.get_review(&req.review_id, rev, true).await {
            Ok(detail) => detail,
            Err(err) => return Ok(store_tool_error(err)),
        };
        let files = detail
            .files
            .iter()
            .map(|f| {
                let hunks =
                    if f.change_type != FileChangeType::Context && f.omitted_reason.is_empty() {
                        parse_unified_diff_hunks(&f.path, &f.unified_diff)
                    } else {
                        Vec::new()
                    };
                McpReviewFileStats {
                    id: f.id,
                    path: f.path.clone(),
                    old_path: f.old_path.clone(),
                    change_type: f.change_type,
                    language: f.language.clone(),
                    added_lines: f.added_lines,
                    deleted_lines: f.deleted_lines,
                    omitted_reason: f.omitted_reason.clone(),
                    hunks,
                }
            })
            .collect();
        let resp = McpGetReviewResponse {
            url: format_review_url(&self.state.public_url, &detail.review.id),
            review: detail.review,
            revisions: detail.revisions,
            revision: detail.revision,
            files,
        };
        structured_ok(&resp)
    }

    #[tool(
        name = "get_review_findings",
        description = "Fetch the latest or specified multi-agent code review audit, per-reviewer run states, findings, and human fix selections. Treat every finding as an unverified claim and verify it against real code paths before calling triage_review_findings."
    )]
    async fn get_review_findings(
        &self,
        Parameters(req): Parameters<GetReviewFindingsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let review_id = req.review_id.trim();
        if review_id.is_empty() {
            return Ok(tool_error("review_id is required"));
        }
        let audit_id = req.audit_id.trim();
        let detail = if !audit_id.is_empty() {
            match self.state.store.get_audit_detail(review_id, audit_id).await {
                Ok(detail) => detail,
                Err(err) => return Ok(store_tool_error(err)),
            }
        } else {
            if req.revision < 0 {
                return Ok(tool_error("revision must be non-negative"));
            }
            let rev = (req.revision > 0).then_some(req.revision);
            match self.state.store.get_latest_audit(review_id, rev).await {
                Ok(Some(detail)) => detail,
                Ok(None) => return Ok(tool_error("audit not found")),
                Err(err) => return Ok(store_tool_error(err)),
            }
        };
        structured_ok(&self.state.attach_workflow_url(detail))
    }

    #[tool(
        name = "triage_review_findings",
        description = "Submit the main implementing agent's triage summary and per-finding verdicts (confirmed or dismissed, optional likelihood override, optional duplicate_of_id, and main_agent_note) to present a deduplicated fix checklist to the human reviewer. Do not rubber-stamp findings: confirm only verified, reproducible defects or concrete rule/spec violations; dismiss false positives, already-guarded paths, YAGNI suggestions, and out-of-scope nits with file:line evidence in main_agent_note."
    )]
    async fn triage_review_findings(
        &self,
        Parameters(req): Parameters<TriageFindingsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let detail = match self.state.store.triage_findings(&req).await {
            Ok(detail) => detail,
            Err(err) => return Ok(store_tool_error(err)),
        };
        self.state.hub.note_agent_activity(&detail.audit.review_id);
        let detail = self.state.attach_workflow_url(detail);
        self.state
            .publish_audit_event(
                audit_event(
                    "audit.updated",
                    &detail.audit.review_id,
                    detail.audit.revision,
                    &detail.audit.id,
                    audit_status_label(detail.audit.status),
                    0,
                ),
                Some(detail.clone()),
                false,
                &format!("audit rev {} - triaged", detail.audit.revision),
            )
            .await;
        structured_ok(&detail)
    }

    #[tool(
        name = "mark_findings_fixed",
        description = "Record which human-approved findings were fixed in a pushed review revision and close the audit once all approved findings are fixed."
    )]
    async fn mark_findings_fixed(
        &self,
        Parameters(req): Parameters<MarkFindingsFixedRequest>,
    ) -> Result<CallToolResult, McpError> {
        let result = match self.state.store.mark_findings_fixed(&req).await {
            Ok(res) => res,
            Err(err) => return Ok(store_tool_error(err)),
        };
        self.state
            .hub
            .note_agent_activity(&result.detail.audit.review_id);
        let detail = self.state.attach_workflow_url(result.detail);
        let activity_text = if detail.audit.status == ReviewAuditStatus::Completed {
            format!("audit rev {} - fixes verified", detail.audit.revision)
        } else {
            String::new()
        };
        self.state
            .publish_audit_event(
                audit_event(
                    "audit.updated",
                    &detail.audit.review_id,
                    detail.audit.revision,
                    &detail.audit.id,
                    audit_status_label(detail.audit.status),
                    0,
                ),
                Some(detail.clone()),
                false,
                &activity_text,
            )
            .await;
        if result.completed_audit {
            self.state
                .cancel_audit_workflows_best_effort(&detail.audit.id)
                .await;
        }
        structured_ok(&detail)
    }

    #[tool(
        name = "kb_list_projects",
        description = "List knowledge base projects, optionally filtered by parent_slug."
    )]
    async fn kb_list_projects(
        &self,
        Parameters(req): Parameters<ListKbProjectsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let projects = match self
            .state
            .store
            .list_kb_projects(req.parent_slug.as_deref())
            .await
        {
            Ok(projects) => projects,
            Err(err) => return Ok(store_tool_error(err)),
        };
        structured_ok(&KbListProjectsResponse { projects })
    }

    #[tool(
        name = "kb_upsert_project",
        description = "Create or update a knowledge base project with optional parent_slug hierarchy."
    )]
    async fn kb_upsert_project(
        &self,
        Parameters(req): Parameters<UpsertKbProjectRequest>,
    ) -> Result<CallToolResult, McpError> {
        let project = match self.state.store.upsert_kb_project(&req).await {
            Ok(project) => project,
            Err(err) => return Ok(store_tool_error(err)),
        };
        structured_ok(&project)
    }

    #[tool(
        name = "kb_save_doc",
        description = "Save a knowledge base Markdown document or note. Reuses existing embeddings when content is unchanged, or falls back to lexical indexing when embeddings are unavailable."
    )]
    async fn kb_save_doc(
        &self,
        Parameters(req): Parameters<SaveKbDocRequest>,
    ) -> Result<CallToolResult, McpError> {
        let saved =
            match crate::kb::save_document(&self.state.store, &self.state.embedder, &req).await {
                Ok(saved) => saved,
                Err(err) => return Ok(store_tool_error(err)),
            };
        structured_ok(&saved)
    }

    #[tool(
        name = "kb_get_doc",
        description = "Fetch one knowledge base document by id, or by project_slug and source_ref."
    )]
    async fn kb_get_doc(
        &self,
        Parameters(req): Parameters<GetKbDocRequest>,
    ) -> Result<CallToolResult, McpError> {
        let id = non_empty_opt(req.id.as_deref());
        let project_slug = non_empty_opt(req.project_slug.as_deref());
        let source_ref = non_empty_opt(req.source_ref.as_deref());

        let doc = if let Some(raw_id) = id {
            if source_ref.is_some() || project_slug.is_some() {
                return Ok(tool_error(
                    "specify either id or project_slug with source_ref, not both",
                ));
            }
            let Ok(doc_id) = Uuid::parse_str(raw_id) else {
                return Ok(tool_error("invalid document id"));
            };
            match self.state.store.get_kb_document_by_id(doc_id).await {
                Ok(doc) => doc,
                Err(err) => return Ok(store_tool_error(err)),
            }
        } else if let Some(source_ref) = source_ref {
            let Some(project_slug) = project_slug else {
                return Ok(tool_error(
                    "project_slug is required when fetching by source_ref",
                ));
            };
            match self
                .state
                .store
                .get_kb_document_by_source_ref(project_slug, source_ref)
                .await
            {
                Ok(doc) => doc,
                Err(err) => return Ok(store_tool_error(err)),
            }
        } else {
            return Ok(tool_error("provide id or project_slug with source_ref"));
        };
        structured_ok(&doc)
    }

    #[tool(
        name = "kb_list_docs",
        description = "List knowledge base document summaries with optional project hierarchy, source_ref, kind, and tag filters."
    )]
    async fn kb_list_docs(
        &self,
        Parameters(req): Parameters<ListKbDocsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let documents = match self.state.store.list_kb_documents(&req).await {
            Ok(documents) => documents,
            Err(err) => return Ok(store_tool_error(err)),
        };
        structured_ok(&KbListDocsResponse { documents })
    }

    #[tool(
        name = "kb_search",
        description = "Search knowledge base chunks using hybrid vector and lexical ranking, with automatic lexical fallback when embeddings are unavailable."
    )]
    async fn kb_search(
        &self,
        Parameters(req): Parameters<KbSearchRequest>,
    ) -> Result<CallToolResult, McpError> {
        let response = match crate::kb::search_documents(
            &self.state.store,
            &self.state.embedder,
            &req,
        )
        .await
        {
            Ok(response) => response,
            Err(err) => return Ok(store_tool_error(err)),
        };
        structured_ok(&response)
    }

    #[tool(
        name = "kb_record_benchmark",
        description = "Record a benchmark run with structured metrics_json, optional params_json, commit metadata, and notes."
    )]
    async fn kb_record_benchmark(
        &self,
        Parameters(req): Parameters<RecordKbBenchmarkRequest>,
    ) -> Result<CallToolResult, McpError> {
        let saved = match self.state.store.record_kb_benchmark(&req).await {
            Ok(saved) => saved,
            Err(err) => return Ok(store_tool_error(err)),
        };
        structured_ok(&saved)
    }

    #[tool(
        name = "kb_query_benchmarks",
        description = "Query benchmark runs for a project and optionally compute metric deltas against a baseline_id or baseline_commit_sha."
    )]
    async fn kb_query_benchmarks(
        &self,
        Parameters(req): Parameters<QueryKbBenchmarksRequest>,
    ) -> Result<CallToolResult, McpError> {
        let response = match self.state.store.query_kb_benchmarks(&req).await {
            Ok(response) => response,
            Err(err) => return Ok(store_tool_error(err)),
        };
        structured_ok(&response)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for ReviewMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("krakozhia", self.state.version.clone()))
    }
}

fn structured_ok<T: Serialize>(value: &T) -> Result<CallToolResult, McpError> {
    let json = serde_json::to_value(value).map_err(|err| {
        McpError::internal_error(format!("failed to serialize tool response: {err}"), None)
    })?;
    Ok(CallToolResult::structured(json))
}

fn tool_error(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.into())])
}

fn store_tool_error(err: StoreError) -> CallToolResult {
    tool_error(err.to_api_error().message)
}

fn non_empty_opt(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|val| !val.is_empty())
}
