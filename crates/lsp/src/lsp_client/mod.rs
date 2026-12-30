//! LSP server session lifecycle, document sync, and semantic navigation queries.

mod decode;
mod jsonrpc;
mod spawn;
mod targets;

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use chrono::Utc;
use krakozhia_protocol::lsp::{LspServerState, LspServerStatus};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use url::Url;

pub(crate) use self::decode::{
    DocumentSymbolsResult, HoverResult, IncomingCallsResult, LocationsResult, MacroExpansionResult,
};
use self::decode::{
    collect_symbols, extract_hover_text, normalize_incoming_calls, normalize_locations_value,
};
use self::jsonrpc::JsonRpcClient;
use self::spawn::spawn_spec;
pub(crate) use self::targets::{LspLanguage, LspTargetKey, detect_lsp_targets};
use crate::config::LspConfig;
use crate::error::LspServiceError;
use crate::workspace::paths::{
    CanonicalRoots, MAX_SOURCE_FILE_BYTES, read_utf8_file_bounded, utf8_col_to_utf16,
};

const MAX_HOVER_BYTES: usize = 16 * 1024;
const MAX_MACRO_BYTES: usize = 64 * 1024;
const DEFAULT_LOCATION_LIMIT: usize = 50;
const MAX_LOCATION_LIMIT: usize = 200;
const DEFAULT_SYMBOL_LIMIT: usize = 200;
const MAX_SYMBOL_LIMIT: usize = 500;
const NOTIFY_SEND_TIMEOUT: Duration = Duration::from_secs(5);

struct PreparedPosition {
    uri: String,
    position: Value,
}

struct ModifiedDoc {
    rel_path: String,
    uri: String,
    text: String,
}

struct ClosedDoc {
    rel_path: String,
    uri: String,
}

struct PreparedSyncChanges {
    watched_changes: Vec<Value>,
    did_changes: Vec<ModifiedDoc>,
    closed_docs: Vec<ClosedDoc>,
}

/// Active LSP server session attached to one workspace root.
pub(crate) struct LspSession {
    pub key: LspTargetKey,
    client: JsonRpcClient,
    roots: Arc<CanonicalRoots>,
    opened_docs: Mutex<HashMap<String, i32>>,
    state: Mutex<LspServerState>,
    last_used_epoch_secs: AtomicI64,
}

impl LspSession {
    /// Spawns, initializes, and begins warming an LSP server for `key`.
    pub(crate) async fn start(
        key: LspTargetKey,
        cfg: &LspConfig,
        ws_dir: &Path,
        repo_dir: &Path,
        compile_db_dir: Option<&Path>,
    ) -> Result<(Arc<Self>, LspServerStatus), LspServiceError> {
        let project_root = if key.root_rel_path.is_empty() {
            repo_dir.to_path_buf()
        } else {
            repo_dir.join(&key.root_rel_path)
        };
        let repo_dir_owned = repo_dir.to_path_buf();
        let allow_roots = cfg.allow_dependency_roots.clone();
        let (canon_root, roots) = tokio::task::spawn_blocking(move || {
            let canon_project = fs::canonicalize(&project_root).unwrap_or(project_root);
            let roots = CanonicalRoots::new(&repo_dir_owned, &allow_roots);
            (canon_project, roots)
        })
        .await
        .map_err(|err| LspServiceError::Internal(format!("root canonicalize failed: {err}")))?;
        let roots = Arc::new(roots.ok_or_else(|| {
            LspServiceError::NotFound("workspace repository directory is missing".to_string())
        })?);
        let root_uri = Url::from_file_path(&canon_root)
            .map_err(|()| LspServiceError::Internal("invalid workspace root URI".to_string()))?
            .to_string();

        let spec = spawn_spec(key.language, cfg, ws_dir, compile_db_dir)?;
        let client = JsonRpcClient::spawn(&spec.program, &spec.args, &canon_root, &spec.envs)?;

        let init_params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "workspaceFolders": [{ "uri": root_uri, "name": "workspace" }],
            "capabilities": {
                "textDocument": {
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "definition": { "linkSupport": true },
                    "references": {},
                    "implementation": { "linkSupport": true },
                    "callHierarchy": {},
                    "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                    "synchronization": { "didSave": true, "dynamicRegistration": false }
                },
                "workspace": {
                    "configuration": true,
                    "workspaceFolders": true,
                    "didChangeWatchedFiles": { "dynamicRegistration": false }
                },
                "window": {
                    "workDoneProgress": true
                },
                "experimental": {
                    "serverStatusNotification": true
                }
            },
            "initializationOptions": spec.init_options,
        });

        if let Err(err) = client
            .request("initialize", init_params, cfg.warm_timeout)
            .await
        {
            client.shutdown().await;
            return Err(err);
        }
        if let Err(err) = client
            .notify("initialized", json!({}), NOTIFY_SEND_TIMEOUT)
            .await
        {
            client.shutdown().await;
            return Err(err);
        }

        let require_status = key.language == LspLanguage::Rust;
        let ready = client
            .wait_quiescent(cfg.warm_timeout, require_status)
            .await;
        let state = if ready {
            LspServerState::Ready
        } else if client.is_alive() {
            LspServerState::Warming
        } else {
            LspServerState::Failed
        };

        let status = LspServerStatus {
            language: key.language.as_str().to_string(),
            server: key.language.server_name().to_string(),
            state,
            root_rel_path: key.root_rel_path.clone(),
            detail: match state {
                LspServerState::Ready => "indexed".to_string(),
                LspServerState::Warming => "indexing in progress".to_string(),
                LspServerState::Failed => "server exited during warmup".to_string(),
                LspServerState::Unavailable => "unavailable".to_string(),
            },
        };

        let session = Arc::new(Self {
            key,
            client,
            roots,
            opened_docs: Mutex::new(HashMap::new()),
            state: Mutex::new(state),
            last_used_epoch_secs: AtomicI64::new(Utc::now().timestamp()),
        });
        Ok((session, status))
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.client.is_alive()
    }

    pub(crate) fn touch(&self) {
        self.last_used_epoch_secs
            .store(Utc::now().timestamp(), Ordering::Release);
    }

    pub(crate) fn last_used_epoch_secs(&self) -> i64 {
        self.last_used_epoch_secs.load(Ordering::Acquire)
    }

    pub(crate) async fn status(&self) -> LspServerStatus {
        let require_status = self.key.language == LspLanguage::Rust;
        let mut state_guard = self.state.lock().await;
        if !self.client.is_alive() {
            *state_guard = LspServerState::Failed;
        } else if *state_guard == LspServerState::Warming
            && self.client.is_quiescent(require_status).await
        {
            *state_guard = LspServerState::Ready;
        }
        let state = *state_guard;
        drop(state_guard);
        LspServerStatus {
            language: self.key.language.as_str().to_string(),
            server: self.key.language.server_name().to_string(),
            state,
            root_rel_path: self.key.root_rel_path.clone(),
            detail: String::new(),
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.client.shutdown().await;
    }

    /// Sends document updates and watched-file notifications for an incremental revision sync.
    pub(crate) async fn sync_changes(
        &self,
        created: &[String],
        modified: &[String],
        deleted: &[String],
    ) {
        self.touch();
        let opened_snapshot: HashMap<String, i32> = self.opened_docs.lock().await.clone();
        let roots = Arc::clone(&self.roots);
        let created_vec = created.to_vec();
        let modified_vec = modified.to_vec();
        let deleted_vec = deleted.to_vec();

        let prepared = tokio::task::spawn_blocking(move || {
            let mut watched_changes = Vec::new();
            let mut did_changes = Vec::new();
            for rel in &created_vec {
                if let Ok(resolved) = roots.resolve_workspace_file(rel)
                    && let Ok(uri) = Url::from_file_path(&resolved.abs_path)
                {
                    watched_changes.push(json!({ "uri": uri.to_string(), "type": 1 }));
                }
            }
            for rel in &modified_vec {
                if let Ok(resolved) = roots.resolve_workspace_file(rel)
                    && let Ok(uri) = Url::from_file_path(&resolved.abs_path)
                {
                    let uri_str = uri.to_string();
                    watched_changes.push(json!({ "uri": uri_str, "type": 2 }));
                    if opened_snapshot.contains_key(&resolved.rel_path)
                        && let Ok(text) =
                            read_utf8_file_bounded(&resolved.abs_path, MAX_SOURCE_FILE_BYTES, false)
                    {
                        did_changes.push(ModifiedDoc {
                            rel_path: resolved.rel_path,
                            uri: uri_str,
                            text,
                        });
                    }
                }
            }
            let mut closed_docs = Vec::new();
            for rel in &deleted_vec {
                let abs_path = roots.repo_root.join(rel);
                if let Ok(uri) = Url::from_file_path(&abs_path) {
                    let uri_str = uri.to_string();
                    watched_changes.push(json!({ "uri": uri_str, "type": 3 }));
                    closed_docs.push(ClosedDoc {
                        rel_path: rel.clone(),
                        uri: uri_str,
                    });
                }
            }
            PreparedSyncChanges {
                watched_changes,
                did_changes,
                closed_docs,
            }
        })
        .await;

        let Ok(prepared) = prepared else {
            return;
        };

        for doc in prepared.did_changes {
            let version = {
                let mut opened = self.opened_docs.lock().await;
                if let Some(ver) = opened.get_mut(&doc.rel_path) {
                    *ver += 1;
                    Some(*ver)
                } else {
                    None
                }
            };
            if let Some(ver) = version {
                let _ = self
                    .client
                    .notify(
                        "textDocument/didChange",
                        json!({
                            "textDocument": { "uri": doc.uri, "version": ver },
                            "contentChanges": [{ "text": doc.text }],
                        }),
                        NOTIFY_SEND_TIMEOUT,
                    )
                    .await;
                let _ = self
                    .client
                    .notify(
                        "textDocument/didSave",
                        json!({ "textDocument": { "uri": doc.uri } }),
                        NOTIFY_SEND_TIMEOUT,
                    )
                    .await;
            }
        }

        for doc in prepared.closed_docs {
            let was_open = self
                .opened_docs
                .lock()
                .await
                .remove(&doc.rel_path)
                .is_some();
            if was_open {
                let _ = self
                    .client
                    .notify(
                        "textDocument/didClose",
                        json!({ "textDocument": { "uri": doc.uri } }),
                        NOTIFY_SEND_TIMEOUT,
                    )
                    .await;
            }
        }

        if !prepared.watched_changes.is_empty() {
            let _ = self
                .client
                .notify(
                    "workspace/didChangeWatchedFiles",
                    json!({ "changes": prepared.watched_changes }),
                    NOTIFY_SEND_TIMEOUT,
                )
                .await;
        }
    }

    pub(crate) async fn hover(
        &self,
        rel_path: &str,
        line: u32,
        character: u32,
        timeout: Duration,
    ) -> Result<HoverResult, LspServiceError> {
        self.touch();
        let pos = self.prepare_position(rel_path, line, character).await?;
        let result = self
            .client
            .request(
                "textDocument/hover",
                json!({
                    "textDocument": { "uri": pos.uri },
                    "position": pos.position,
                }),
                timeout,
            )
            .await?;
        let raw_text = extract_hover_text(result.get("contents"));
        let truncated = raw_text.len() > MAX_HOVER_BYTES;
        let content = krakozhia_protocol::truncate_utf8(&raw_text, MAX_HOVER_BYTES).to_string();
        Ok(HoverResult {
            path: rel_path.to_string(),
            line,
            character,
            content,
            truncated,
        })
    }

    pub(crate) async fn definition(
        &self,
        rel_path: &str,
        line: u32,
        character: u32,
        timeout: Duration,
    ) -> Result<LocationsResult, LspServiceError> {
        self.touch();
        let pos = self.prepare_position(rel_path, line, character).await?;
        let result = self
            .client
            .request(
                "textDocument/definition",
                json!({ "textDocument": { "uri": pos.uri }, "position": pos.position }),
                timeout,
            )
            .await?;
        self.normalize_locations_async(result, DEFAULT_LOCATION_LIMIT)
            .await
    }

    pub(crate) async fn references(
        &self,
        rel_path: &str,
        line: u32,
        character: u32,
        include_declaration: bool,
        limit: Option<usize>,
        timeout: Duration,
    ) -> Result<LocationsResult, LspServiceError> {
        self.touch();
        let pos = self.prepare_position(rel_path, line, character).await?;
        let result = self
            .client
            .request(
                "textDocument/references",
                json!({
                    "textDocument": { "uri": pos.uri },
                    "position": pos.position,
                    "context": { "includeDeclaration": include_declaration },
                }),
                timeout,
            )
            .await?;
        let effective_limit = limit
            .unwrap_or(DEFAULT_LOCATION_LIMIT)
            .clamp(1, MAX_LOCATION_LIMIT);
        self.normalize_locations_async(result, effective_limit)
            .await
    }

    pub(crate) async fn implementations(
        &self,
        rel_path: &str,
        line: u32,
        character: u32,
        limit: Option<usize>,
        timeout: Duration,
    ) -> Result<LocationsResult, LspServiceError> {
        self.touch();
        let pos = self.prepare_position(rel_path, line, character).await?;
        let result = self
            .client
            .request(
                "textDocument/implementation",
                json!({ "textDocument": { "uri": pos.uri }, "position": pos.position }),
                timeout,
            )
            .await?;
        let effective_limit = limit
            .unwrap_or(DEFAULT_LOCATION_LIMIT)
            .clamp(1, MAX_LOCATION_LIMIT);
        self.normalize_locations_async(result, effective_limit)
            .await
    }

    pub(crate) async fn incoming_calls(
        &self,
        rel_path: &str,
        line: u32,
        character: u32,
        limit: Option<usize>,
        timeout: Duration,
    ) -> Result<IncomingCallsResult, LspServiceError> {
        self.touch();
        let pos = self.prepare_position(rel_path, line, character).await?;
        let prepared = self
            .client
            .request(
                "textDocument/prepareCallHierarchy",
                json!({ "textDocument": { "uri": pos.uri }, "position": pos.position }),
                timeout,
            )
            .await?;
        let Some(item) = prepared.as_array().and_then(|arr| arr.first()) else {
            return Ok(IncomingCallsResult {
                target_name: String::new(),
                callers: Vec::new(),
                truncated: false,
            });
        };
        let target_name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let incoming = self
            .client
            .request(
                "callHierarchy/incomingCalls",
                json!({ "item": item }),
                timeout,
            )
            .await?;
        let effective_limit = limit
            .unwrap_or(DEFAULT_LOCATION_LIMIT)
            .clamp(1, MAX_LOCATION_LIMIT);
        let roots = Arc::clone(&self.roots);
        tokio::task::spawn_blocking(move || {
            normalize_incoming_calls(target_name, &incoming, &roots, effective_limit)
        })
        .await
        .map_err(|err| LspServiceError::Internal(format!("call hierarchy decode failed: {err}")))
    }

    pub(crate) async fn document_symbols(
        &self,
        rel_path: &str,
        limit: Option<usize>,
        timeout: Duration,
    ) -> Result<DocumentSymbolsResult, LspServiceError> {
        self.touch();
        let roots = Arc::clone(&self.roots);
        let rel_owned = rel_path.to_string();
        let (resolved, file_text) = tokio::task::spawn_blocking(move || {
            let resolved = roots.resolve_workspace_file(&rel_owned)?;
            let text = read_utf8_file_bounded(&resolved.abs_path, MAX_SOURCE_FILE_BYTES, false)?;
            Ok::<_, LspServiceError>((resolved, text))
        })
        .await
        .map_err(|err| LspServiceError::Internal(format!("symbol file read failed: {err}")))??;

        let uri = self
            .ensure_opened(&resolved.abs_path, &resolved.rel_path, &file_text)
            .await?;
        let raw = self
            .client
            .request(
                "textDocument/documentSymbol",
                json!({ "textDocument": { "uri": uri } }),
                timeout,
            )
            .await?;
        let effective_limit = limit
            .unwrap_or(DEFAULT_SYMBOL_LIMIT)
            .clamp(1, MAX_SYMBOL_LIMIT);
        let file_lines: Vec<&str> = file_text.lines().collect();
        let mut symbols = Vec::new();
        let mut truncated = false;
        if let Some(items) = raw.as_array() {
            collect_symbols(
                items,
                None,
                &file_lines,
                effective_limit,
                &mut symbols,
                &mut truncated,
            );
        }
        Ok(DocumentSymbolsResult {
            path: resolved.rel_path,
            symbols,
            truncated,
        })
    }

    pub(crate) async fn expand_macro(
        &self,
        rel_path: &str,
        line: u32,
        character: u32,
        timeout: Duration,
    ) -> Result<MacroExpansionResult, LspServiceError> {
        if self.key.language != LspLanguage::Rust {
            return Err(LspServiceError::InvalidArgument(
                "lsp_expand_macro is supported only for Rust files".to_string(),
            ));
        }
        self.touch();
        let pos = self.prepare_position(rel_path, line, character).await?;
        let result = self
            .client
            .request(
                "rust-analyzer/expandMacro",
                json!({ "textDocument": { "uri": pos.uri }, "position": pos.position }),
                timeout,
            )
            .await?;
        let name = result
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let raw_expansion = result
            .get("expansion")
            .and_then(Value::as_str)
            .unwrap_or("");
        let truncated = raw_expansion.len() > MAX_MACRO_BYTES;
        let expansion =
            krakozhia_protocol::truncate_utf8(raw_expansion, MAX_MACRO_BYTES).to_string();
        Ok(MacroExpansionResult {
            name,
            expansion,
            truncated,
        })
    }

    async fn normalize_locations_async(
        &self,
        value: Value,
        limit: usize,
    ) -> Result<LocationsResult, LspServiceError> {
        let roots = Arc::clone(&self.roots);
        tokio::task::spawn_blocking(move || normalize_locations_value(&value, &roots, limit))
            .await
            .map_err(|err| LspServiceError::Internal(format!("location decode failed: {err}")))
    }

    async fn prepare_position(
        &self,
        rel_path: &str,
        one_based_line: u32,
        one_based_char: u32,
    ) -> Result<PreparedPosition, LspServiceError> {
        if one_based_line < 1 || one_based_char < 1 {
            return Err(LspServiceError::InvalidArgument(
                "line and character must be >= 1".to_string(),
            ));
        }
        let roots = Arc::clone(&self.roots);
        let rel_owned = rel_path.to_string();
        let (resolved, text) = tokio::task::spawn_blocking(move || {
            let resolved = roots.resolve_workspace_file(&rel_owned)?;
            let text = read_utf8_file_bounded(&resolved.abs_path, MAX_SOURCE_FILE_BYTES, false)?;
            Ok::<_, LspServiceError>((resolved, text))
        })
        .await
        .map_err(|err| LspServiceError::Internal(format!("source file read failed: {err}")))??;

        let uri = self
            .ensure_opened(&resolved.abs_path, &resolved.rel_path, &text)
            .await?;
        let line_text = text
            .lines()
            .nth((one_based_line - 1) as usize)
            .unwrap_or("");
        let utf16_col = utf8_col_to_utf16(line_text, one_based_char);
        Ok(PreparedPosition {
            uri,
            position: json!({
                "line": one_based_line - 1,
                "character": utf16_col,
            }),
        })
    }

    async fn ensure_opened(
        &self,
        abs_path: &Path,
        rel_path: &str,
        text: &str,
    ) -> Result<String, LspServiceError> {
        let uri = Url::from_file_path(abs_path)
            .map_err(|()| LspServiceError::Internal("invalid document file URI".to_string()))?
            .to_string();
        let mut opened = self.opened_docs.lock().await;
        if opened.contains_key(rel_path) {
            return Ok(uri);
        }
        self.client
            .notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": self.key.language.language_id(rel_path),
                        "version": 1,
                        "text": text,
                    }
                }),
                NOTIFY_SEND_TIMEOUT,
            )
            .await?;
        opened.insert(rel_path.to_string(), 1);
        Ok(uri)
    }
}
