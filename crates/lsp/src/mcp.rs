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
                    workspace_id: workspace_id_from_parts(&parts).unwrap_or("<missing>"),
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

const MAX_LOG_PATH_BYTES: usize = 256;
const MAX_LOG_ERROR_BYTES: usize = 1024;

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
        let ws_id = workspace_id_from_parts(parts);
        let res = async {
            let ws_id = ws_id.ok_or_else(|| {
                LspServiceError::InvalidArgument("missing workspace_id".to_string())
            })?;
            let (entry, _guard) = self.manager.acquire_workspace_read(ws_id).await?;
            op(entry).await
        }
        .await;
        self.finish_tool(
            ToolLogContext {
                workspace_id: ws_id.unwrap_or("<missing>"),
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
                let log_path = krakozhia_protocol::sanitize_inline(
                    log_ctx.path.unwrap_or(""),
                    Some(MAX_LOG_PATH_BYTES),
                );
                let log_error = krakozhia_protocol::sanitize_inline(
                    &err.to_string(),
                    Some(MAX_LOG_ERROR_BYTES),
                );
                tracing::warn!(
                    workspace_id = log_ctx.workspace_id,
                    tool = log_ctx.tool,
                    path = log_path.as_str(),
                    error_kind = err.kind(),
                    error = log_error.as_str(),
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

fn workspace_id_from_parts(parts: &Parts) -> Option<&str> {
    parts
        .extensions
        .get::<WorkspaceId>()
        .map(|id| id.0.as_str())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io;
    use std::sync::{Arc, Mutex};

    use krakozhia_artifacts::{ArtifactError, ArtifactStore};
    use tracing::field::{Field, Visit};
    use tracing::{Event, Level, Subscriber};
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};

    use super::*;
    use crate::config::LspConfig;

    #[derive(Debug, Clone)]
    struct CapturedEvent {
        level: Level,
        fields: BTreeMap<String, String>,
    }

    #[derive(Default)]
    struct FieldCollector(BTreeMap<String, String>);

    impl Visit for FieldCollector {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_string(), value.to_string());
        }

        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0
                .insert(field.name().to_string(), format!("{value:?}"));
        }
    }

    #[derive(Clone, Default)]
    struct CaptureLayer(Arc<Mutex<Vec<CapturedEvent>>>);

    impl CaptureLayer {
        fn events(&self) -> Vec<CapturedEvent> {
            self.0.lock().unwrap().clone()
        }
    }

    impl<S: Subscriber> Layer<S> for CaptureLayer {
        fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
            let mut collector = FieldCollector::default();
            event.record(&mut collector);
            self.0.lock().unwrap().push(CapturedEvent {
                level: *event.metadata().level(),
                fields: collector.0,
            });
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
                "io error: secret",
                "workspace filesystem error",
            ),
            (
                "artifact",
                LspServiceError::Artifact(ArtifactError::NotFound("reviews/x.tar.zst".to_string())),
                "artifact not found: reviews/x.tar.zst",
                "snapshot artifact not found",
            ),
        ];

        for (expected_kind, err, expected_log_msg, expected_client_msg) in cases {
            assert_eq!(err.kind(), expected_kind);
            let metrics = Arc::new(MetricsRegistry::new());
            let server = test_server(Arc::clone(&metrics));
            let layer = CaptureLayer::default();
            let subscriber = tracing_subscriber::registry().with(layer.clone());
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
            assert_eq!(result.content.len(), 1, "case {expected_kind}");
            let client_text = result.content[0]
                .as_text()
                .expect("expected text content block")
                .text
                .as_str();
            assert_eq!(client_text, expected_client_msg, "case {expected_kind}");

            let events = layer.events();
            assert_eq!(events.len(), 1, "case {expected_kind}: {events:?}");
            assert_eq!(events[0].level, Level::WARN, "case {expected_kind}");
            assert_eq!(
                events[0].fields.get("workspace_id").map(String::as_str),
                Some("rev-0123456789ab")
            );
            assert_eq!(
                events[0].fields.get("tool").map(String::as_str),
                Some("lsp_references")
            );
            assert_eq!(
                events[0].fields.get("path").map(String::as_str),
                Some("src/lib.rs")
            );
            assert_eq!(
                events[0].fields.get("error_kind").map(String::as_str),
                Some(expected_kind)
            );
            assert_eq!(
                events[0].fields.get("error").map(String::as_str),
                Some(expected_log_msg)
            );
            assert_eq!(
                events[0].fields.get("message").map(String::as_str),
                Some("lsp mcp tool call failed")
            );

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
        let layer = CaptureLayer::default();
        let subscriber = tracing_subscriber::registry().with(layer.clone());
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
            layer.events().is_empty(),
            "unexpected ok event: {:?}",
            layer.events()
        );
        assert!(
            metrics
                .render(0, 0)
                .contains("krakozhia_lsp_tool_calls_total{tool=\"lsp_hover\",outcome=\"ok\"} 1")
        );
    }

    #[test]
    fn finish_tool_sanitizes_and_caps_logged_path_and_error() {
        let metrics = Arc::new(MetricsRegistry::new());
        let server = test_server(metrics);
        let layer = CaptureLayer::default();
        let subscriber = tracing_subscriber::registry().with(layer.clone());
        let raw_path = format!("src/\n`bad`\x07\"/{}", "p".repeat(320));
        let raw_error = format!("line1\n\x1b[31mred\x1b[0m\t\"q\" {}", "e".repeat(1200));
        let expected_path =
            krakozhia_protocol::sanitize_inline(&raw_path, Some(MAX_LOG_PATH_BYTES));
        let expected_error =
            krakozhia_protocol::sanitize_inline(&raw_error, Some(MAX_LOG_ERROR_BYTES));

        let _ = tracing::subscriber::with_default(subscriber, || {
            server.finish_tool::<serde_json::Value>(
                ToolLogContext {
                    workspace_id: "rev-0123456789ab",
                    tool: "lsp_references",
                    path: Some(&raw_path),
                },
                Err(LspServiceError::Internal(raw_error.clone())),
            )
        })
        .unwrap();

        let events = layer.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].level, Level::WARN);
        let logged_path = events[0].fields.get("path").unwrap();
        let logged_error = events[0].fields.get("error").unwrap();
        assert_eq!(logged_path, &expected_path);
        assert_eq!(logged_error, &expected_error);
        assert!(logged_path.len() <= MAX_LOG_PATH_BYTES);
        assert!(logged_error.len() <= MAX_LOG_ERROR_BYTES);
        assert!(logged_path.ends_with("..."));
        assert!(logged_error.ends_with("..."));
        assert!(!logged_path.contains('\n') && !logged_path.contains('\x07'));
        assert!(!logged_error.contains('\n') && !logged_error.contains('\x1b'));
    }
}
