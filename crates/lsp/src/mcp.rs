//! Stateless `rmcp` Streamable HTTP MCP server exposing 9 read-only LSP and AST tools.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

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
use crate::lsp_client::{LspLanguage, LspSession};
use crate::metrics::MetricsRegistry;
use crate::workspace::paths::{read_dependency_lines, resolve_dependency_file};
use crate::workspace::{WorkspaceEntry, WorkspaceManager};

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
    path: String,
    /// 1-based line number.
    line: u32,
    /// 1-based Unicode character column.
    character: u32,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct ReferencesRequest {
    /// Repository-relative POSIX file path.
    path: String,
    /// 1-based line number.
    line: u32,
    /// 1-based Unicode character column.
    character: u32,
    /// Include the symbol declaration itself in the results.
    #[serde(default)]
    include_declaration: bool,
    /// Maximum number of locations returned (default 50, max 200).
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct LimitedPositionRequest {
    /// Repository-relative POSIX file path.
    path: String,
    /// 1-based line number.
    line: u32,
    /// 1-based Unicode character column.
    character: u32,
    /// Maximum number of items returned (default 50, max 200).
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct DocumentSymbolsRequest {
    /// Repository-relative POSIX file path.
    path: String,
    /// Maximum number of symbols returned (default 200, max 500).
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct ReadDependencyFileRequest {
    /// Allowlisted absolute dependency path or workspace-relative `node_modules/...` path.
    path: String,
    /// 1-based start line number.
    start_line: u32,
    /// 1-based inclusive end line number.
    end_line: u32,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
struct AstSearchRequest {
    /// `ast-grep` structural pattern string.
    pattern: String,
    /// Language identifier (for example `rust`, `go`, `typescript`, `tsx`, `c`, `swift`).
    language: String,
    /// Optional repository-relative glob filter.
    #[serde(default)]
    path_glob: Option<String>,
    /// Maximum number of matches returned (default 50, max 200).
    #[serde(default)]
    limit: Option<usize>,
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
        self.with_lsp_session(
            "lsp_hover",
            &parts,
            req.path,
            |session, path, timeout| async move {
                session.hover(&path, req.line, req.character, timeout).await
            },
        )
        .await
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
        self.with_lsp_session(
            "lsp_definition",
            &parts,
            req.path,
            |session, path, timeout| async move {
                session
                    .definition(&path, req.line, req.character, timeout)
                    .await
            },
        )
        .await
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
        self.with_lsp_session(
            "lsp_references",
            &parts,
            req.path,
            |session, path, timeout| async move {
                session
                    .references(
                        &path,
                        req.line,
                        req.character,
                        req.include_declaration,
                        req.limit,
                        timeout,
                    )
                    .await
            },
        )
        .await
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
        self.with_lsp_session(
            "lsp_implementations",
            &parts,
            req.path,
            |session, path, timeout| async move {
                session
                    .implementations(&path, req.line, req.character, req.limit, timeout)
                    .await
            },
        )
        .await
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
        self.with_lsp_session(
            "lsp_incoming_calls",
            &parts,
            req.path,
            |session, path, timeout| async move {
                session
                    .incoming_calls(&path, req.line, req.character, req.limit, timeout)
                    .await
            },
        )
        .await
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
        self.with_lsp_session(
            "lsp_document_symbols",
            &parts,
            req.path,
            |session, path, timeout| async move {
                session.document_symbols(&path, req.limit, timeout).await
            },
        )
        .await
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
        if LspLanguage::from_file_path(&req.path) != Some(LspLanguage::Rust) {
            return self.finish_tool::<serde_json::Value>(
                ToolLogContext {
                    workspace_id: workspace_id_label(&parts),
                    tool: "lsp_expand_macro",
                    path: Some(&req.path),
                },
                Err(LspServiceError::InvalidArgument(
                    "lsp_expand_macro is supported only for Rust files".to_string(),
                )),
            );
        }
        self.with_lsp_session(
            "lsp_expand_macro",
            &parts,
            req.path,
            |session, path, timeout| async move {
                session
                    .expand_macro(&path, req.line, req.character, timeout)
                    .await
            },
        )
        .await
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
        let allow_roots = self.manager.config().allow_dependency_roots.clone();
        let log_path = req.path.clone();
        self.with_workspace(
            "lsp_read_dependency_file",
            &parts,
            Some(&log_path),
            |entry| async move {
                let repo_dir = entry.repo_dir.clone();
                tokio::task::spawn_blocking(move || {
                    let resolved = resolve_dependency_file(&repo_dir, &allow_roots, &req.path)?;
                    read_dependency_lines(&resolved, req.start_line, req.end_line)
                })
                .await
                .map_err(|err| {
                    LspServiceError::Internal(format!("dependency read failed: {err}"))
                })?
            },
        )
        .await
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
        let ast_grep_bin = self.manager.config().ast_grep_bin.clone();
        let req_timeout = self.manager.config().request_timeout;
        let log_glob = req.path_glob.clone();
        self.with_workspace(
            "ast_search",
            &parts,
            log_glob.as_deref(),
            |entry| async move {
                run_ast_search(
                    &ast_grep_bin,
                    &entry.repo_dir,
                    &AstSearchQuery {
                        pattern: req.pattern,
                        language: req.language,
                        path_glob: req.path_glob,
                        limit: req.limit,
                    },
                    req_timeout,
                )
                .await
            },
        )
        .await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for LspMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("krakozhia-lsp", self.version.clone()))
    }
}

struct ToolLogContext<'a> {
    workspace_id: &'a str,
    tool: &'a str,
    path: Option<&'a str>,
}

impl LspMcpServer {
    async fn with_workspace<T, F, Fut>(
        &self,
        tool: &str,
        parts: &Parts,
        path: Option<&str>,
        op: F,
    ) -> Result<CallToolResult, McpError>
    where
        T: Serialize,
        F: FnOnce(Arc<WorkspaceEntry>) -> Fut,
        Fut: Future<Output = Result<T, LspServiceError>>,
    {
        let res = async {
            let ws_id = workspace_id_from_parts(parts)?;
            let (entry, _guard) = self.manager.acquire_workspace_read(&ws_id).await?;
            op(entry).await
        }
        .await;
        self.finish_tool(
            ToolLogContext {
                workspace_id: workspace_id_label(parts),
                tool,
                path,
            },
            res,
        )
    }

    async fn with_lsp_session<T, F, Fut>(
        &self,
        tool: &str,
        parts: &Parts,
        path: String,
        op: F,
    ) -> Result<CallToolResult, McpError>
    where
        T: Serialize,
        F: FnOnce(Arc<LspSession>, String, Duration) -> Fut,
        Fut: Future<Output = Result<T, LspServiceError>>,
    {
        let req_timeout = self.manager.config().request_timeout;
        let log_path = path.clone();
        self.with_workspace(tool, parts, Some(&log_path), |entry| async move {
            let session = self.manager.ensure_session_for_file(&entry, &path).await?;
            op(session, path, req_timeout).await
        })
        .await
    }

    fn finish_tool<T: Serialize>(
        &self,
        log_ctx: ToolLogContext<'_>,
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
                self.metrics.inc_tool_call(log_ctx.tool, "ok");
                Ok(CallToolResult::structured(json))
            }
            Err(err) => {
                tracing::warn!(
                    workspace_id = log_ctx.workspace_id,
                    tool = log_ctx.tool,
                    path = log_ctx.path.unwrap_or(""),
                    error_kind = err.kind(),
                    error = %err,
                    "lsp mcp tool call failed"
                );
                self.metrics.inc_tool_call(log_ctx.tool, "error");
                Ok(CallToolResult::error(vec![ContentBlock::text(
                    err.client_message().to_string(),
                )]))
            }
        }
    }
}

fn workspace_id_label(parts: &Parts) -> &str {
    parts
        .extensions
        .get::<WorkspaceId>()
        .map_or("<missing>", |id| id.0.as_str())
}

fn workspace_id_from_parts(parts: &Parts) -> Result<String, LspServiceError> {
    parts
        .extensions
        .get::<WorkspaceId>()
        .map(|id| id.0.clone())
        .ok_or_else(|| LspServiceError::InvalidArgument("missing workspace_id".to_string()))
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use krakozhia_artifacts::{ArtifactError, ArtifactStore};

    use super::*;
    use crate::config::LspConfig;

    #[derive(Clone, Default)]
    struct SharedLogBuf(Arc<Mutex<Vec<u8>>>);

    impl SharedLogBuf {
        fn contents(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    impl io::Write for SharedLogBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SharedLogBuf {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn test_server(metrics: Arc<MetricsRegistry>) -> LspMcpServer {
        let cfg = LspConfig::from_lookup(|_| None).unwrap();
        let manager = WorkspaceManager::new(ArtifactStore::in_memory(), cfg, Arc::clone(&metrics));
        LspMcpServer {
            manager,
            metrics,
            version: "test".to_string(),
            tool_router: LspMcpServer::tool_router(),
        }
    }

    #[test]
    fn finish_tool_logs_error_context_and_redacts_client_message() {
        let cases = [
            (
                "invalid_argument",
                LspServiceError::InvalidArgument("bad cursor".to_string()),
                "bad cursor",
                "bad cursor",
            ),
            (
                "not_found",
                LspServiceError::NotFound("workspace missing".to_string()),
                "workspace missing",
                "workspace missing",
            ),
            (
                "unavailable",
                LspServiceError::Unavailable("lsp stopped".to_string()),
                "lsp stopped",
                "lsp stopped",
            ),
            (
                "timeout",
                LspServiceError::Timeout("request timed out".to_string()),
                "request timed out",
                "request timed out",
            ),
            (
                "internal",
                LspServiceError::Internal("jsonrpc -32603: failed".to_string()),
                "jsonrpc -32603: failed",
                "internal lsp service error",
            ),
            (
                "io",
                LspServiceError::Io(io::Error::new(io::ErrorKind::PermissionDenied, "secret")),
                "secret",
                "workspace filesystem error",
            ),
            (
                "artifact",
                LspServiceError::Artifact(ArtifactError::NotFound("reviews/x.tar.zst".to_string())),
                "reviews/x.tar.zst",
                "snapshot artifact not found",
            ),
        ];

        for (expected_kind, err, expected_log_msg, expected_client_msg) in cases {
            assert_eq!(err.kind(), expected_kind);
            let metrics = Arc::new(MetricsRegistry::new());
            let server = test_server(Arc::clone(&metrics));
            let buf = SharedLogBuf::default();
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .without_time()
                .with_writer(buf.clone())
                .finish();
            let ctx = ToolLogContext {
                workspace_id: "rev-0123456789ab",
                tool: "lsp_references",
                path: Some("src/lib.rs"),
            };

            let result = tracing::subscriber::with_default(subscriber, || {
                server.finish_tool::<serde_json::Value>(ctx, Err(err))
            })
            .unwrap();

            assert_eq!(result.is_error, Some(true));
            let serialized = serde_json::to_string(&result.content).unwrap();
            assert!(
                serialized.contains(expected_client_msg),
                "case {expected_kind}: expected {expected_client_msg:?} in {serialized}"
            );
            let log_output = buf.contents();
            assert!(
                log_output.contains("WARN"),
                "case {expected_kind}: missing WARN in {log_output:?}"
            );
            for needle in [
                "rev-0123456789ab",
                "lsp_references",
                "src/lib.rs",
                expected_kind,
                expected_log_msg,
            ] {
                assert!(
                    log_output.contains(needle),
                    "case {expected_kind}: missing {needle:?} in {log_output:?}"
                );
            }
            let rendered = metrics.render(0, 0);
            assert!(
                rendered.contains(
                    "krakozhia_lsp_tool_calls_total{tool=\"lsp_references\",outcome=\"error\"} 1"
                ),
                "case {expected_kind}: unexpected metrics {rendered}"
            );
        }

        let metrics = Arc::new(MetricsRegistry::new());
        let server = test_server(Arc::clone(&metrics));
        let buf = SharedLogBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_writer(buf.clone())
            .finish();
        let ok_res = tracing::subscriber::with_default(subscriber, || {
            server.finish_tool(
                ToolLogContext {
                    workspace_id: "rev-0123456789ab",
                    tool: "lsp_hover",
                    path: Some("src/main.rs"),
                },
                Ok(serde_json::json!({"ok": true})),
            )
        })
        .unwrap();
        assert_ne!(ok_res.is_error, Some(true));
        assert!(
            buf.contents().is_empty(),
            "unexpected ok log: {}",
            buf.contents()
        );
        assert!(
            metrics
                .render(0, 0)
                .contains("krakozhia_lsp_tool_calls_total{tool=\"lsp_hover\",outcome=\"ok\"} 1")
        );
    }
}
