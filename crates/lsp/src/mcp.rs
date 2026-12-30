//! Stateless `rmcp` Streamable HTTP MCP server exposing 9 read-only LSP and AST tools.

use std::sync::Arc;

use axum::http::request::Parts;
use rmcp::handler::server::common::Extension;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData as McpError, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::ast_search::{AstSearchQuery, run_ast_search};
use crate::error::LspServiceError;
use crate::http::MAX_HTTP_BODY_BYTES;
use crate::lsp_client::LspLanguage;
use crate::metrics::MetricsRegistry;
use crate::workspace::WorkspaceManager;
use crate::workspace::paths::{read_dependency_lines, resolve_dependency_file};

/// Request extension injected by the `/mcp/{workspace_id}` HTTP handler.
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceId(pub String);

/// MCP server handler exposing semantic LSP navigation, dependency reads, and AST search.
#[derive(Clone)]
pub(crate) struct LspMcpServer {
    manager: WorkspaceManager,
    metrics: Arc<MetricsRegistry>,
    version: String,
    tool_router: ToolRouter<Self>,
}

/// Builds a shared stateless `rmcp` Streamable HTTP service mounted under `/mcp/{workspace_id}`.
pub(crate) fn streamable_http_service(
    manager: WorkspaceManager,
    metrics: Arc<MetricsRegistry>,
    version: String,
    cancellation_token: CancellationToken,
) -> StreamableHttpService<LspMcpServer, NeverSessionManager> {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .disable_allowed_hosts()
        .with_max_request_body_bytes(MAX_HTTP_BODY_BYTES)
        .with_cancellation_token(cancellation_token);
    StreamableHttpService::new(
        move || {
            Ok(LspMcpServer {
                manager: manager.clone(),
                metrics: Arc::clone(&metrics),
                version: version.clone(),
                tool_router: LspMcpServer::tool_router(),
            })
        },
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct PositionRequest {
    /// Repository-relative POSIX file path.
    pub path: String,
    /// 1-based line number.
    pub line: u32,
    /// 1-based Unicode character column.
    pub character: u32,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct ReferencesRequest {
    /// Repository-relative POSIX file path.
    pub path: String,
    /// 1-based line number.
    pub line: u32,
    /// 1-based Unicode character column.
    pub character: u32,
    /// Include the symbol declaration itself in the results.
    #[serde(default)]
    pub include_declaration: bool,
    /// Maximum number of locations returned (default 50, max 200).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct LimitedPositionRequest {
    /// Repository-relative POSIX file path.
    pub path: String,
    /// 1-based line number.
    pub line: u32,
    /// 1-based Unicode character column.
    pub character: u32,
    /// Maximum number of items returned (default 50, max 200).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct DocumentSymbolsRequest {
    /// Repository-relative POSIX file path.
    pub path: String,
    /// Maximum number of symbols returned (default 200, max 500).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct ReadDependencyFileRequest {
    /// Allowlisted absolute dependency path or workspace-relative `node_modules/...` path.
    pub path: String,
    /// 1-based start line number.
    pub start_line: u32,
    /// 1-based inclusive end line number.
    pub end_line: u32,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct AstSearchRequest {
    /// `ast-grep` structural pattern string.
    pub pattern: String,
    /// Language identifier (for example `rust`, `go`, `typescript`, `tsx`, `c`, `swift`).
    pub language: String,
    /// Optional repository-relative glob filter.
    #[serde(default)]
    pub path_glob: Option<String>,
    /// Maximum number of matches returned (default 50, max 200).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[tool_router]
impl LspMcpServer {
    #[tool(
        name = "lsp_hover",
        description = "Return compiler-resolved type signature and documentation at a 1-based line and character position."
    )]
    async fn lsp_hover(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(req): Parameters<PositionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let res = async {
            let ws_id = workspace_id_from_parts(&parts)?;
            let entry = self.manager.get_or_reload_workspace(&ws_id).await?;
            let _guard = entry.lifecycle.read().await;
            let session = self
                .manager
                .ensure_session_for_file(&entry, &req.path)
                .await?;
            session
                .hover(
                    &req.path,
                    req.line,
                    req.character,
                    self.manager.config().request_timeout,
                )
                .await
        }
        .await;
        self.finish_tool("lsp_hover", res)
    }

    #[tool(
        name = "lsp_definition",
        description = "Resolve go-to-definition locations (1-based) for the symbol at path:line:character."
    )]
    async fn lsp_definition(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(req): Parameters<PositionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let res = async {
            let ws_id = workspace_id_from_parts(&parts)?;
            let entry = self.manager.get_or_reload_workspace(&ws_id).await?;
            let _guard = entry.lifecycle.read().await;
            let session = self
                .manager
                .ensure_session_for_file(&entry, &req.path)
                .await?;
            session
                .definition(
                    &req.path,
                    req.line,
                    req.character,
                    self.manager.config().request_timeout,
                )
                .await
        }
        .await;
        self.finish_tool("lsp_definition", res)
    }

    #[tool(
        name = "lsp_references",
        description = "Find semantic references (1-based) to the symbol at path:line:character."
    )]
    async fn lsp_references(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(req): Parameters<ReferencesRequest>,
    ) -> Result<CallToolResult, McpError> {
        let res = async {
            let ws_id = workspace_id_from_parts(&parts)?;
            let entry = self.manager.get_or_reload_workspace(&ws_id).await?;
            let _guard = entry.lifecycle.read().await;
            let session = self
                .manager
                .ensure_session_for_file(&entry, &req.path)
                .await?;
            session
                .references(
                    &req.path,
                    req.line,
                    req.character,
                    req.include_declaration,
                    req.limit,
                    self.manager.config().request_timeout,
                )
                .await
        }
        .await;
        self.finish_tool("lsp_references", res)
    }

    #[tool(
        name = "lsp_implementations",
        description = "Find trait, interface, or abstract method implementations (1-based) at path:line:character."
    )]
    async fn lsp_implementations(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(req): Parameters<LimitedPositionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let res = async {
            let ws_id = workspace_id_from_parts(&parts)?;
            let entry = self.manager.get_or_reload_workspace(&ws_id).await?;
            let _guard = entry.lifecycle.read().await;
            let session = self
                .manager
                .ensure_session_for_file(&entry, &req.path)
                .await?;
            session
                .implementations(
                    &req.path,
                    req.line,
                    req.character,
                    req.limit,
                    self.manager.config().request_timeout,
                )
                .await
        }
        .await;
        self.finish_tool("lsp_implementations", res)
    }

    #[tool(
        name = "lsp_incoming_calls",
        description = "Return incoming call hierarchy callers (1-based) for the callable at path:line:character."
    )]
    async fn lsp_incoming_calls(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(req): Parameters<LimitedPositionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let res = async {
            let ws_id = workspace_id_from_parts(&parts)?;
            let entry = self.manager.get_or_reload_workspace(&ws_id).await?;
            let _guard = entry.lifecycle.read().await;
            let session = self
                .manager
                .ensure_session_for_file(&entry, &req.path)
                .await?;
            session
                .incoming_calls(
                    &req.path,
                    req.line,
                    req.character,
                    req.limit,
                    self.manager.config().request_timeout,
                )
                .await
        }
        .await;
        self.finish_tool("lsp_incoming_calls", res)
    }

    #[tool(
        name = "lsp_document_symbols",
        description = "List semantic symbols (1-based ranges) declared in a repository file."
    )]
    async fn lsp_document_symbols(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(req): Parameters<DocumentSymbolsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let res = async {
            let ws_id = workspace_id_from_parts(&parts)?;
            let entry = self.manager.get_or_reload_workspace(&ws_id).await?;
            let _guard = entry.lifecycle.read().await;
            let session = self
                .manager
                .ensure_session_for_file(&entry, &req.path)
                .await?;
            session
                .document_symbols(&req.path, req.limit, self.manager.config().request_timeout)
                .await
        }
        .await;
        self.finish_tool("lsp_document_symbols", res)
    }

    #[tool(
        name = "lsp_expand_macro",
        description = "Expand a Rust macro or attribute invocation at a 1-based line and character position."
    )]
    async fn lsp_expand_macro(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(req): Parameters<PositionRequest>,
    ) -> Result<CallToolResult, McpError> {
        let res = async {
            if LspLanguage::from_file_path(&req.path) != Some(LspLanguage::Rust) {
                return Err(LspServiceError::InvalidArgument(
                    "lsp_expand_macro is supported only for Rust files".to_string(),
                ));
            }
            let ws_id = workspace_id_from_parts(&parts)?;
            let entry = self.manager.get_or_reload_workspace(&ws_id).await?;
            let _guard = entry.lifecycle.read().await;
            let session = self
                .manager
                .ensure_session_for_file(&entry, &req.path)
                .await?;
            session
                .expand_macro(
                    &req.path,
                    req.line,
                    req.character,
                    self.manager.config().request_timeout,
                )
                .await
        }
        .await;
        self.finish_tool("lsp_expand_macro", res)
    }

    #[tool(
        name = "lsp_read_dependency_file",
        description = "Read a bounded 1-based line range from an allowlisted dependency file or workspace node_modules file."
    )]
    async fn lsp_read_dependency_file(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(req): Parameters<ReadDependencyFileRequest>,
    ) -> Result<CallToolResult, McpError> {
        let res = async {
            let ws_id = workspace_id_from_parts(&parts)?;
            let entry = self.manager.get_or_reload_workspace(&ws_id).await?;
            let _guard = entry.lifecycle.read().await;
            let repo_dir = entry.repo_dir.clone();
            let allow_roots = self.manager.config().allow_dependency_roots.clone();
            let path = req.path;
            let start_line = req.start_line;
            let end_line = req.end_line;
            tokio::task::spawn_blocking(move || {
                let resolved = resolve_dependency_file(&repo_dir, &allow_roots, &path)?;
                read_dependency_lines(&resolved, start_line, end_line)
            })
            .await
            .map_err(|err| LspServiceError::Internal(format!("dependency read failed: {err}")))?
        }
        .await;
        self.finish_tool("lsp_read_dependency_file", res)
    }

    #[tool(
        name = "ast_search",
        description = "Run a structural ast-grep query across the workspace and return 1-based match locations."
    )]
    async fn ast_search(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(req): Parameters<AstSearchRequest>,
    ) -> Result<CallToolResult, McpError> {
        let res = async {
            let ws_id = workspace_id_from_parts(&parts)?;
            let entry = self.manager.get_or_reload_workspace(&ws_id).await?;
            let _guard = entry.lifecycle.read().await;
            run_ast_search(
                &self.manager.config().ast_grep_bin,
                &entry.repo_dir,
                &AstSearchQuery {
                    pattern: req.pattern,
                    language: req.language,
                    path_glob: req.path_glob,
                    limit: req.limit,
                },
                self.manager.config().request_timeout,
            )
            .await
        }
        .await;
        self.finish_tool("ast_search", res)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for LspMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("krakozhia-lsp", self.version.clone()))
    }
}

impl LspMcpServer {
    fn finish_tool<T: Serialize>(
        &self,
        tool: &str,
        res: Result<T, LspServiceError>,
    ) -> Result<CallToolResult, McpError> {
        match res {
            Ok(value) => {
                let json = serde_json::to_value(value).map_err(|err| {
                    McpError::internal_error(
                        format!("failed to serialize tool response: {err}"),
                        None,
                    )
                })?;
                self.metrics.inc_tool_call(tool, "ok");
                Ok(CallToolResult::structured(json))
            }
            Err(err) => {
                self.metrics.inc_tool_call(tool, "error");
                Ok(CallToolResult::error(vec![ContentBlock::text(
                    err.client_message().to_string(),
                )]))
            }
        }
    }
}

fn workspace_id_from_parts(parts: &Parts) -> Result<String, LspServiceError> {
    parts
        .extensions
        .get::<WorkspaceId>()
        .map(|id| id.0.clone())
        .ok_or_else(|| LspServiceError::InvalidArgument("missing workspace_id".to_string()))
}
