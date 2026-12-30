//! LSP server lifecycle management, document sync, and normalized semantic queries.

mod jsonrpc;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use chrono::Utc;
use krakozhia_protocol::lsp::{LspServerState, LspServerStatus};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use url::Url;
use walkdir::WalkDir;

use self::jsonrpc::JsonRpcClient;
use crate::config::LspConfig;
use crate::error::LspServiceError;
use crate::workspace::paths::{
    normalize_lsp_uri, resolve_workspace_file, utf8_col_to_utf16, utf16_col_to_utf8,
};

const MAX_HOVER_BYTES: usize = 16 * 1024;
const MAX_MACRO_BYTES: usize = 64 * 1024;
const MAX_SOURCE_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_LINE_PREVIEW_BYTES: usize = 240;
const DEFAULT_LOCATION_LIMIT: usize = 50;
const MAX_LOCATION_LIMIT: usize = 200;
const DEFAULT_SYMBOL_LIMIT: usize = 200;
const MAX_SYMBOL_LIMIT: usize = 500;

/// Supported language servers managed by `krakozhia-lsp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum LspLanguage {
    Rust,
    Go,
    TypeScript,
    C,
    Swift,
}

impl LspLanguage {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Go => "go",
            Self::TypeScript => "typescript",
            Self::C => "c",
            Self::Swift => "swift",
        }
    }

    pub(crate) const fn server_name(self) -> &'static str {
        match self {
            Self::Rust => "rust-analyzer",
            Self::Go => "gopls",
            Self::TypeScript => "typescript-language-server",
            Self::C => "clangd",
            Self::Swift => "sourcekit-lsp",
        }
    }

    pub(crate) fn from_file_path(rel_path: &str) -> Option<Self> {
        let lower = rel_path.to_ascii_lowercase();
        let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
        match ext {
            "rs" => Some(Self::Rust),
            "go" => Some(Self::Go),
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => Some(Self::TypeScript),
            "c" | "h" | "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => Some(Self::C),
            "swift" => Some(Self::Swift),
            _ => None,
        }
    }

    pub(crate) fn language_id(self, rel_path: &str) -> &'static str {
        let ext = rel_path
            .rsplit_once('.')
            .map_or("", |(_, e)| e)
            .to_ascii_lowercase();
        match (self, ext.as_str()) {
            (Self::Rust, _) => "rust",
            (Self::Go, _) => "go",
            (Self::TypeScript, "tsx") => "typescriptreact",
            (Self::TypeScript, "jsx") => "javascriptreact",
            (Self::TypeScript, "js" | "mjs" | "cjs") => "javascript",
            (Self::TypeScript, _) => "typescript",
            (Self::C, "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx") => "cpp",
            (Self::C, _) => "c",
            (Self::Swift, _) => "swift",
        }
    }

    pub(crate) fn is_manifest_path(self, rel_path: &str) -> bool {
        let base = rel_path.rsplit('/').next().unwrap_or(rel_path);
        match self {
            Self::Rust => matches!(base, "Cargo.toml" | "Cargo.lock" | "build.rs"),
            Self::Go => matches!(base, "go.mod" | "go.sum" | "go.work" | "go.work.sum"),
            Self::TypeScript => matches!(
                base,
                "package.json" | "pnpm-lock.yaml" | "package-lock.json" | "tsconfig.json"
            ),
            Self::C => matches!(base, "compile_commands.json"),
            Self::Swift => matches!(base, "Package.swift" | "Package.resolved"),
        }
    }

    fn from_hint(raw: &str) -> Option<Self> {
        let lowered = raw.trim().to_ascii_lowercase();
        match lowered.as_str() {
            "rust" | "rs" => Some(Self::Rust),
            "go" | "golang" => Some(Self::Go),
            "typescript" | "ts" | "tsx" | "javascript" | "js" | "jsx" => Some(Self::TypeScript),
            "c" | "cpp" | "cc" | "cxx" => Some(Self::C),
            "swift" => Some(Self::Swift),
            _ => None,
        }
    }
}

/// Unique key identifying one LSP server instance within a workspace.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LspTargetKey {
    pub language: LspLanguage,
    pub root_rel_path: String,
}

/// Normalized hover response.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct HoverResult {
    pub path: String,
    pub line: u32,
    pub character: u32,
    pub content: String,
    pub truncated: bool,
}

/// Normalized source location with 1-based line and column coordinates.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct LocationEntry {
    pub path: String,
    pub in_workspace: bool,
    pub line: u32,
    pub character: u32,
    pub end_line: u32,
    pub end_character: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// Normalized list of locations returned by definition, references, or implementations.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct LocationsResult {
    pub locations: Vec<LocationEntry>,
    pub total: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub filtered_outside_allowlist: usize,
}

/// Normalized incoming call hierarchy item.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct IncomingCallEntry {
    pub caller_name: String,
    pub kind: String,
    pub path: String,
    pub in_workspace: bool,
    pub line: u32,
    pub character: u32,
    pub call_sites: Vec<u32>,
}

/// Normalized response for `lsp_incoming_calls`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct IncomingCallsResult {
    pub target_name: String,
    pub callers: Vec<IncomingCallEntry>,
    pub truncated: bool,
}

/// Normalized document symbol entry.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct SymbolEntry {
    pub name: String,
    pub kind: String,
    pub line: u32,
    pub character: u32,
    pub end_line: u32,
    pub end_character: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
}

/// Normalized response for `lsp_document_symbols`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct DocumentSymbolsResult {
    pub path: String,
    pub symbols: Vec<SymbolEntry>,
    pub truncated: bool,
}

/// Normalized response for `lsp_expand_macro`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct MacroExpansionResult {
    pub name: String,
    pub expansion: String,
    pub truncated: bool,
}

struct SpawnSpec {
    program: String,
    args: Vec<String>,
    envs: Vec<(String, String)>,
    init_options: Value,
}

fn read_text_bounded(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_SOURCE_FILE_BYTES {
        return None;
    }
    let mut raw = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_SOURCE_FILE_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_SOURCE_FILE_BYTES {
        return None;
    }
    String::from_utf8(raw).ok()
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

/// Detects `(language, root_rel_path)` targets relevant to the changed files and language hints.
pub(crate) fn detect_lsp_targets(
    repo_dir: &Path,
    changed_files: &[String],
    language_hints: &[String],
    compile_db_dir: Option<&Path>,
) -> Vec<LspTargetKey> {
    let mut targets = BTreeMap::new();
    let mut wanted_langs = HashSet::new();
    for hint in language_hints {
        if let Some(lang) = LspLanguage::from_hint(hint) {
            wanted_langs.insert(lang);
        }
    }
    for rel in changed_files {
        if let Some(lang) = LspLanguage::from_file_path(rel) {
            wanted_langs.insert(lang);
            if let Some(root_rel) = find_project_root_for_file(repo_dir, rel, lang, compile_db_dir)
            {
                targets.insert(
                    LspTargetKey {
                        language: lang,
                        root_rel_path: root_rel,
                    },
                    (),
                );
            }
        }
    }

    // Fallback: if hints requested a language without a file match, scan shallow manifests.
    for lang in wanted_langs {
        if targets.keys().any(|k| k.language == lang) {
            continue;
        }
        if let Some(root_rel) = find_repo_root_for_language(repo_dir, lang, compile_db_dir) {
            targets.insert(
                LspTargetKey {
                    language: lang,
                    root_rel_path: root_rel,
                },
                (),
            );
        }
    }
    targets.into_keys().collect()
}

fn find_project_root_for_file(
    repo_dir: &Path,
    rel_path: &str,
    lang: LspLanguage,
    compile_db_dir: Option<&Path>,
) -> Option<String> {
    match lang {
        LspLanguage::Rust => {
            if repo_dir.join("Cargo.toml").is_file() {
                return Some(String::new());
            }
            find_nearest_ancestor_with_marker(repo_dir, rel_path, &["Cargo.toml"])
        }
        LspLanguage::Go => {
            if repo_dir.join("go.work").is_file() {
                return Some(String::new());
            }
            find_nearest_ancestor_with_marker(repo_dir, rel_path, &["go.mod"])
        }
        LspLanguage::TypeScript => find_nearest_ancestor_with_marker(
            repo_dir,
            rel_path,
            &["tsconfig.json", "package.json"],
        ),
        LspLanguage::C => compile_db_dir.map(|_| String::new()),
        LspLanguage::Swift => {
            find_nearest_ancestor_with_marker(repo_dir, rel_path, &["Package.swift"])
        }
    }
}

fn find_repo_root_for_language(
    repo_dir: &Path,
    lang: LspLanguage,
    compile_db_dir: Option<&Path>,
) -> Option<String> {
    let markers: &[&str] = match lang {
        LspLanguage::Rust => &["Cargo.toml"],
        LspLanguage::Go => &["go.work", "go.mod"],
        LspLanguage::TypeScript => &["tsconfig.json", "package.json"],
        LspLanguage::C => return compile_db_dir.map(|_| String::new()),
        LspLanguage::Swift => &["Package.swift"],
    };
    for marker in markers {
        if repo_dir.join(marker).is_file() {
            return Some(String::new());
        }
    }
    for entry in WalkDir::new(repo_dir)
        .max_depth(3)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_str().unwrap_or("");
            e.depth() == 0
                || !matches!(
                    name,
                    "target" | "node_modules" | ".git" | "vendor" | ".build"
                )
        })
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let file_name = entry.file_name().to_str().unwrap_or("");
        if markers.contains(&file_name)
            && let Some(parent) = entry.path().parent()
            && let Ok(rel) = parent.strip_prefix(repo_dir)
        {
            return Some(crate::workspace::paths::path_to_posix(rel));
        }
    }
    None
}

fn find_nearest_ancestor_with_marker(
    repo_dir: &Path,
    rel_path: &str,
    markers: &[&str],
) -> Option<String> {
    let start = repo_dir.join(rel_path);
    let mut current = start.parent();
    while let Some(dir) = current {
        if !dir.starts_with(repo_dir) {
            break;
        }
        for marker in markers {
            if dir.join(marker).is_file() {
                let rel = dir.strip_prefix(repo_dir).ok()?;
                return Some(crate::workspace::paths::path_to_posix(rel));
            }
        }
        if dir == repo_dir {
            break;
        }
        current = dir.parent();
    }
    None
}

/// Active LSP server session attached to one workspace root.
pub(crate) struct LspSession {
    pub key: LspTargetKey,
    client: JsonRpcClient,
    repo_dir: PathBuf,
    allow_roots: Vec<PathBuf>,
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
        let canon_root = fs::canonicalize(&project_root).unwrap_or(project_root);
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
        if let Err(err) = client.notify("initialized", json!({})).await {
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
            repo_dir: repo_dir.to_path_buf(),
            allow_roots: cfg.allow_dependency_roots.clone(),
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
        let mut state_guard = self.state.lock().await;
        if !self.client.is_alive() {
            *state_guard = LspServerState::Failed;
        } else if *state_guard == LspServerState::Warming && self.client.is_quiescent().await {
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
        let mut changes = Vec::new();
        for rel in created {
            if let Ok(resolved) = resolve_workspace_file(&self.repo_dir, rel)
                && let Ok(uri) = Url::from_file_path(&resolved.abs_path)
            {
                changes.push(json!({ "uri": uri.to_string(), "type": 1 }));
            }
        }
        for rel in modified {
            if let Ok(resolved) = resolve_workspace_file(&self.repo_dir, rel)
                && let Ok(uri) = Url::from_file_path(&resolved.abs_path)
            {
                let uri_str = uri.to_string();
                changes.push(json!({ "uri": uri_str, "type": 2 }));
                let version = {
                    let mut opened = self.opened_docs.lock().await;
                    if let Some(ver) = opened.get_mut(&resolved.rel_path) {
                        *ver += 1;
                        Some(*ver)
                    } else {
                        None
                    }
                };
                if let Some(ver) = version
                    && let Ok(text) = fs::read_to_string(&resolved.abs_path)
                {
                    let _ = self
                        .client
                        .notify(
                            "textDocument/didChange",
                            json!({
                                "textDocument": { "uri": uri_str, "version": ver },
                                "contentChanges": [{ "text": text }],
                            }),
                        )
                        .await;
                    let _ = self
                        .client
                        .notify(
                            "textDocument/didSave",
                            json!({ "textDocument": { "uri": uri_str } }),
                        )
                        .await;
                }
            }
        }
        let canon_repo = fs::canonicalize(&self.repo_dir).unwrap_or_else(|_| self.repo_dir.clone());
        for rel in deleted {
            let abs_path = canon_repo.join(rel);
            let uri_str = Url::from_file_path(&abs_path).ok().map(|u| u.to_string());
            if let Some(uri_str) = uri_str {
                changes.push(json!({ "uri": uri_str, "type": 3 }));
                let was_open = self.opened_docs.lock().await.remove(rel).is_some();
                if was_open {
                    let _ = self
                        .client
                        .notify(
                            "textDocument/didClose",
                            json!({ "textDocument": { "uri": uri_str } }),
                        )
                        .await;
                }
            }
        }
        if !changes.is_empty() {
            let _ = self
                .client
                .notify(
                    "workspace/didChangeWatchedFiles",
                    json!({ "changes": changes }),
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
        let (uri, _abs, pos) = self.prepare_position(rel_path, line, character).await?;
        let result = self
            .client
            .request(
                "textDocument/hover",
                json!({
                    "textDocument": { "uri": uri },
                    "position": pos,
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
        let (uri, _abs, pos) = self.prepare_position(rel_path, line, character).await?;
        let result = self
            .client
            .request(
                "textDocument/definition",
                json!({ "textDocument": { "uri": uri }, "position": pos }),
                timeout,
            )
            .await?;
        Ok(self.normalize_locations_value(&result, DEFAULT_LOCATION_LIMIT))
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
        let (uri, _abs, pos) = self.prepare_position(rel_path, line, character).await?;
        let result = self
            .client
            .request(
                "textDocument/references",
                json!({
                    "textDocument": { "uri": uri },
                    "position": pos,
                    "context": { "includeDeclaration": include_declaration },
                }),
                timeout,
            )
            .await?;
        let effective_limit = limit
            .unwrap_or(DEFAULT_LOCATION_LIMIT)
            .clamp(1, MAX_LOCATION_LIMIT);
        Ok(self.normalize_locations_value(&result, effective_limit))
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
        let (uri, _abs, pos) = self.prepare_position(rel_path, line, character).await?;
        let result = self
            .client
            .request(
                "textDocument/implementation",
                json!({ "textDocument": { "uri": uri }, "position": pos }),
                timeout,
            )
            .await?;
        let effective_limit = limit
            .unwrap_or(DEFAULT_LOCATION_LIMIT)
            .clamp(1, MAX_LOCATION_LIMIT);
        Ok(self.normalize_locations_value(&result, effective_limit))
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
        let (uri, _abs, pos) = self.prepare_position(rel_path, line, character).await?;
        let prepared = self
            .client
            .request(
                "textDocument/prepareCallHierarchy",
                json!({ "textDocument": { "uri": uri }, "position": pos }),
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
        let mut callers = Vec::new();
        let mut truncated = false;
        let mut file_cache: HashMap<PathBuf, Option<String>> = HashMap::new();
        if let Some(items) = incoming.as_array() {
            for call in items {
                let Some(from) = call.get("from") else {
                    continue;
                };
                let Some(uri_str) = from.get("uri").and_then(Value::as_str) else {
                    continue;
                };
                let Some(norm) = normalize_lsp_uri(uri_str, &self.repo_dir, &self.allow_roots)
                else {
                    continue;
                };
                if callers.len() >= effective_limit {
                    truncated = true;
                    break;
                }
                let range_start = from
                    .pointer("/selectionRange/start")
                    .or_else(|| from.pointer("/range/start"));
                let file_path = if norm.in_workspace {
                    self.repo_dir.join(&norm.path)
                } else {
                    PathBuf::from(&norm.path)
                };
                let text = file_cache
                    .entry(file_path)
                    .or_insert_with_key(|p| read_text_bounded(p))
                    .as_deref();
                let (line_no, col_no) = decode_position(range_start, text);
                let call_sites = call
                    .get("fromRanges")
                    .and_then(Value::as_array)
                    .map(|ranges| {
                        ranges
                            .iter()
                            .filter_map(|r| r.pointer("/start/line").and_then(Value::as_u64))
                            .map(|l| (l as u32).saturating_add(1))
                            .collect()
                    })
                    .unwrap_or_default();
                let kind_num = from.get("kind").and_then(Value::as_u64).unwrap_or(0);
                callers.push(IncomingCallEntry {
                    caller_name: from
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    kind: symbol_kind_name(kind_num).to_string(),
                    path: norm.path,
                    in_workspace: norm.in_workspace,
                    line: line_no,
                    character: col_no,
                    call_sites,
                });
            }
        }
        Ok(IncomingCallsResult {
            target_name,
            callers,
            truncated,
        })
    }

    pub(crate) async fn document_symbols(
        &self,
        rel_path: &str,
        limit: Option<usize>,
        timeout: Duration,
    ) -> Result<DocumentSymbolsResult, LspServiceError> {
        self.touch();
        let resolved = resolve_workspace_file(&self.repo_dir, rel_path)?;
        let file_text = read_text_bounded(&resolved.abs_path).ok_or_else(|| {
            LspServiceError::InvalidArgument(
                "source file exceeds size limit or is not UTF-8".to_string(),
            )
        })?;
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
        let (uri, _abs, pos) = self.prepare_position(rel_path, line, character).await?;
        let result = self
            .client
            .request(
                "rust-analyzer/expandMacro",
                json!({ "textDocument": { "uri": uri }, "position": pos }),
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

    async fn prepare_position(
        &self,
        rel_path: &str,
        one_based_line: u32,
        one_based_char: u32,
    ) -> Result<(String, PathBuf, Value), LspServiceError> {
        if one_based_line < 1 || one_based_char < 1 {
            return Err(LspServiceError::InvalidArgument(
                "line and character must be >= 1".to_string(),
            ));
        }
        let resolved = resolve_workspace_file(&self.repo_dir, rel_path)?;
        let text = read_text_bounded(&resolved.abs_path).ok_or_else(|| {
            LspServiceError::InvalidArgument(
                "source file exceeds size limit or is not UTF-8".to_string(),
            )
        })?;
        let uri = self
            .ensure_opened(&resolved.abs_path, &resolved.rel_path, &text)
            .await?;
        let line_text = text
            .lines()
            .nth((one_based_line - 1) as usize)
            .unwrap_or("");
        let utf16_col = utf8_col_to_utf16(line_text, one_based_char);
        Ok((
            uri,
            resolved.abs_path,
            json!({
                "line": one_based_line - 1,
                "character": utf16_col,
            }),
        ))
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
            )
            .await?;
        opened.insert(rel_path.to_string(), 1);
        Ok(uri)
    }

    fn normalize_locations_value(&self, value: &Value, limit: usize) -> LocationsResult {
        let items: Vec<&Value> = match value {
            Value::Null => Vec::new(),
            Value::Array(arr) => arr.iter().collect(),
            single => vec![single],
        };
        let mut locations = Vec::new();
        let mut filtered_outside_allowlist = 0usize;
        let mut total = 0usize;
        let mut file_cache: HashMap<PathBuf, Option<String>> = HashMap::new();
        for item in items {
            let uri_str = item
                .get("targetUri")
                .or_else(|| item.get("uri"))
                .and_then(Value::as_str);
            let Some(uri_str) = uri_str else {
                continue;
            };
            let Some(norm) = normalize_lsp_uri(uri_str, &self.repo_dir, &self.allow_roots) else {
                filtered_outside_allowlist += 1;
                continue;
            };
            total += 1;
            if locations.len() >= limit {
                continue;
            }
            let range = item
                .get("targetSelectionRange")
                .or_else(|| item.get("targetRange"))
                .or_else(|| item.get("range"));
            let file_path = if norm.in_workspace {
                self.repo_dir.join(&norm.path)
            } else {
                PathBuf::from(&norm.path)
            };
            let text = file_cache
                .entry(file_path)
                .or_insert_with_key(|p| read_text_bounded(p))
                .as_deref();
            let (line, character) = decode_position(range.and_then(|r| r.get("start")), text);
            let (end_line, end_character) = decode_position(range.and_then(|r| r.get("end")), text);
            let preview = text.and_then(|t| line_preview(t, line));
            locations.push(LocationEntry {
                path: norm.path,
                in_workspace: norm.in_workspace,
                line,
                character,
                end_line,
                end_character,
                preview,
            });
        }
        let truncated = total > locations.len();
        LocationsResult {
            locations,
            total,
            truncated,
            filtered_outside_allowlist,
        }
    }
}

fn spawn_spec(
    language: LspLanguage,
    cfg: &LspConfig,
    ws_dir: &Path,
    compile_db_dir: Option<&Path>,
) -> Result<SpawnSpec, LspServiceError> {
    let jobs_str = cfg.max_jobs.to_string();
    match language {
        LspLanguage::Rust => Ok(SpawnSpec {
            program: cfg.binaries.rust_analyzer.clone(),
            args: Vec::new(),
            envs: vec![
                (
                    "CARGO_HOME".to_string(),
                    cfg.cargo_home_dir().to_string_lossy().into_owned(),
                ),
                (
                    "CARGO_TARGET_DIR".to_string(),
                    ws_dir.join("target").to_string_lossy().into_owned(),
                ),
                ("CARGO_BUILD_JOBS".to_string(), jobs_str),
            ],
            init_options: json!({
                "numThreads": cfg.max_jobs,
                "checkOnSave": false,
                "cargo": {
                    "buildScripts": { "enable": true },
                    "targetDir": true
                },
                "procMacro": { "enable": true },
                "files": { "watcher": "client" }
            }),
        }),
        LspLanguage::Go => Ok(SpawnSpec {
            program: cfg.binaries.gopls.clone(),
            args: vec!["serve".to_string()],
            envs: vec![
                (
                    "GOMODCACHE".to_string(),
                    cfg.gomod_dir().to_string_lossy().into_owned(),
                ),
                (
                    "GOCACHE".to_string(),
                    cfg.gobuild_dir().to_string_lossy().into_owned(),
                ),
                (
                    "GOPATH".to_string(),
                    cfg.gopath_dir().to_string_lossy().into_owned(),
                ),
                ("GOMAXPROCS".to_string(), jobs_str),
            ],
            init_options: json!({}),
        }),
        LspLanguage::TypeScript => Ok(SpawnSpec {
            program: cfg.binaries.typescript_server.clone(),
            args: vec!["--stdio".to_string()],
            envs: vec![(
                "PNPM_STORE_DIR".to_string(),
                cfg.pnpm_store_dir().to_string_lossy().into_owned(),
            )],
            init_options: json!({}),
        }),
        LspLanguage::C => {
            let db_dir = compile_db_dir.ok_or_else(|| {
                LspServiceError::Unavailable("compile_commands.json unavailable".to_string())
            })?;
            Ok(SpawnSpec {
                program: cfg.binaries.clangd.clone(),
                args: vec![
                    "--background-index".to_string(),
                    "--clang-tidy=false".to_string(),
                    format!("-j={}", cfg.max_jobs),
                    format!("--compile-commands-dir={}", db_dir.display()),
                ],
                envs: Vec::new(),
                init_options: json!({}),
            })
        }
        LspLanguage::Swift => Ok(SpawnSpec {
            program: cfg.binaries.sourcekit_lsp.clone(),
            args: Vec::new(),
            envs: Vec::new(),
            init_options: json!({}),
        }),
    }
}

fn line_preview(text: &str, one_based_line: u32) -> Option<String> {
    if one_based_line < 1 {
        return None;
    }
    let trimmed = text.lines().nth((one_based_line - 1) as usize)?.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(krakozhia_protocol::truncate_utf8(trimmed, MAX_LINE_PREVIEW_BYTES).to_string())
}

fn decode_position(pos: Option<&Value>, file_text: Option<&str>) -> (u32, u32) {
    let line_zero = pos
        .and_then(|p| p.get("line"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let utf16_col = pos
        .and_then(|p| p.get("character"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let one_based_line = line_zero.saturating_add(1);
    let col_one_based = file_text
        .and_then(|text| text.lines().nth(line_zero as usize))
        .map_or_else(
            || utf16_col.saturating_add(1),
            |line| utf16_col_to_utf8(line, utf16_col),
        );
    (one_based_line, col_one_based)
}

fn extract_hover_text(contents: Option<&Value>) -> String {
    let Some(contents) = contents else {
        return String::new();
    };
    match contents {
        Value::String(s) => s.clone(),
        Value::Object(map) => map
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Value::Array(items) => items
            .iter()
            .map(|item| extract_hover_text(Some(item)))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn collect_symbols(
    items: &[Value],
    container: Option<&str>,
    file_lines: &[&str],
    limit: usize,
    out: &mut Vec<SymbolEntry>,
    truncated: &mut bool,
) {
    for item in items {
        if out.len() >= limit {
            *truncated = true;
            return;
        }
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let kind_num = item.get("kind").and_then(Value::as_u64).unwrap_or(0);
        let range = item
            .get("selectionRange")
            .or_else(|| item.get("range"))
            .or_else(|| item.pointer("/location/range"));
        let start = range.and_then(|r| r.get("start"));
        let end = range.and_then(|r| r.get("end"));
        let start_line_zero = start
            .and_then(|p| p.get("line"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let start_utf16 = start
            .and_then(|p| p.get("character"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let end_line_zero = end
            .and_then(|p| p.get("line"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let end_utf16 = end
            .and_then(|p| p.get("character"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let line = start_line_zero.saturating_add(1);
        let character = file_lines.get(start_line_zero as usize).map_or_else(
            || start_utf16.saturating_add(1),
            |l| utf16_col_to_utf8(l, start_utf16),
        );
        let end_line = end_line_zero.saturating_add(1);
        let end_character = file_lines.get(end_line_zero as usize).map_or_else(
            || end_utf16.saturating_add(1),
            |l| utf16_col_to_utf8(l, end_utf16),
        );
        let own_container = item
            .get("containerName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| container.map(ToOwned::to_owned));
        out.push(SymbolEntry {
            name: name.clone(),
            kind: symbol_kind_name(kind_num).to_string(),
            line,
            character,
            end_line,
            end_character,
            container: own_container,
        });
        if let Some(children) = item.get("children").and_then(Value::as_array) {
            collect_symbols(children, Some(&name), file_lines, limit, out, truncated);
        }
    }
}

fn symbol_kind_name(kind: u64) -> &'static str {
    match kind {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        15 => "string",
        16 => "number",
        17 => "boolean",
        18 => "array",
        19 => "object",
        20 => "key",
        21 => "null",
        22 => "enum_member",
        23 => "struct",
        24 => "event",
        25 => "operator",
        26 => "type_parameter",
        _ => "symbol",
    }
}
