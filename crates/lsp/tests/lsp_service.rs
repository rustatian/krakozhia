//! End-to-end HTTP, MCP, mock LSP, AST search, crash recovery, and eviction tests for `krakozhia-lsp`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use krakozhia_artifacts::{
    ArtifactKey, ArtifactStore, RepoSnapshotInput, SnapshotFileEntry, pack_repo_snapshot_tar_zst,
};
use krakozhia_lsp::config::{LspBinaries, LspConfig};
use krakozhia_lsp::http::build_router_with_shutdown;
use krakozhia_lsp::metrics::MetricsRegistry;
use krakozhia_lsp::workspace::WorkspaceManager;
use krakozhia_protocol::lsp::{
    LSP_PREPARE_WORKSPACE_PATH, LspServerState, LspWorkspaceDeleteResponse,
    LspWorkspacePrepareRequest, LspWorkspacePrepareResponse,
};
use krakozhia_protocol::review::{FileChangeType, RevisionChangedFile, RevisionSnapshotMeta};
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const MOCK_LSP_PY: &str = r#"import json
import os
import sys
import time

log_path = sys.argv[1]
dep_path = sys.argv[2]
dep_uri = "file://" + dep_path
pid = os.getpid()

def log(entry):
    entry["pid"] = pid
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry) + "\n")

def send(obj):
    raw = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(raw)}\r\n\r\n".encode("ascii") + raw)
    sys.stdout.buffer.flush()

def read_msg():
    content_len = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        stripped = line.decode("ascii", errors="replace").strip()
        if stripped == "":
            break
        if ":" in stripped:
            name, value = stripped.split(":", 1)
            if name.strip().lower() == "content-length":
                content_len = int(value.strip())
    if content_len is None:
        return None
    body = sys.stdin.buffer.read(content_len)
    if not body:
        return None
    return json.loads(body.decode("utf-8"))

doc_uri = None
old_uri = None
supports_server_status = False

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    msg_id = msg.get("id")
    params = msg.get("params") or {}

    if method is None and msg_id is not None:
        log({"reply_id": msg_id, "result": msg.get("result")})
        continue

    td = params.get("textDocument") or {}
    event = {"method": method, "uri": td.get("uri")}
    if "position" in params:
        event["position"] = params["position"]
    if "version" in td:
        event["version"] = td["version"]
    if "contentChanges" in params:
        event["contentChanges"] = params["contentChanges"]
    if "changes" in params:
        event["changes"] = params["changes"]
    log(event)

    if method == "initialize":
        time.sleep(0.05)
        root_uri = params.get("rootUri") or ""
        caps = params.get("capabilities") or {}
        supports_server_status = bool((caps.get("experimental") or {}).get("serverStatusNotification"))
        doc_uri = root_uri + "/src/lib.rs"
        old_uri = root_uri + "/src/old.rs"
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"capabilities": {"hoverProvider": True}}})
        send({"jsonrpc": "2.0", "id": 9001, "method": "window/workDoneProgress/create", "params": {"token": "idx"}})
        send({"jsonrpc": "2.0", "id": 9002, "method": "workspace/configuration", "params": {"items": [{"section": "rust-analyzer"}]}})
    elif method == "initialized":
        send({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "idx", "value": {"kind": "begin", "title": "indexing"}}})
        send({"jsonrpc": "2.0", "method": "$/progress", "params": {"token": "idx", "value": {"kind": "end"}}})
        if supports_server_status:
            send({"jsonrpc": "2.0", "method": "experimental/serverStatus", "params": {"quiescent": True}})
    elif method == "textDocument/hover":
        if (td.get("uri") or "").endswith("/src/crash.rs"):
            os._exit(2)
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"contents": {"kind": "markdown", "value": "fn demo() -> usize"}}})
    elif method == "textDocument/definition":
        uri = td["uri"]
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": [
                {"uri": uri, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 7}}},
                {"uri": dep_uri, "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 5}}},
                {"uri": "file:///etc/passwd", "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 4}}}
            ]
        })
    elif method == "textDocument/references":
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": [
                {"uri": doc_uri, "range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 11}}},
                {"uri": old_uri, "range": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 10}}}
            ]
        })
    elif method == "textDocument/implementation":
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": [{"uri": doc_uri, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 7}}}]
        })
    elif method == "textDocument/prepareCallHierarchy":
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": [{
                "name": "demo",
                "kind": 12,
                "uri": doc_uri,
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 10}},
                "selectionRange": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 11}}
            }]
        })
    elif method == "callHierarchy/incomingCalls":
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": [{
                "from": {
                    "name": "main",
                    "kind": 12,
                    "uri": doc_uri,
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 10}},
                    "selectionRange": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 4}}
                },
                "fromRanges": [{"start": {"line": 0, "character": 2}, "end": {"line": 0, "character": 6}}]
            }]
        })
    elif method == "textDocument/documentSymbol":
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": [{
                "name": "demo",
                "kind": 12,
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 15}},
                "selectionRange": {"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 11}},
                "children": [{
                    "name": "inner",
                    "kind": 13,
                    "range": {"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 5}},
                    "selectionRange": {"start": {"line": 0, "character": 1}, "end": {"line": 0, "character": 5}}
                }]
            }]
        })
    elif method == "rust-analyzer/expandMacro":
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"name": "demo!", "expansion": "fn expanded() {}"}})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": msg_id, "result": None})
    elif method == "exit":
        break
"#;

const MOCK_AST_GREP_SH: &str = r#"#!/bin/sh
printf '%s\n' '{"text":"demo(1)","range":{"start":{"line":0,"column":0},"end":{"line":0,"column":7}},"file":"src/lib.rs"}'
printf '%s\n' '{"text":"demo(2)","range":{"start":{"line":1,"column":2},"end":{"line":1,"column":9}},"file":"src/lib.rs"}'
printf '%s\n' '{"text":"demo(3)","range":{"start":{"line":2,"column":0},"end":{"line":2,"column":7}},"file":"src/keep.rs"}'
exit 0
"#;

fn shell_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn write_mock_lsp_wrapper(tmp: &Path, log_file: &Path, dep_file: &Path) -> PathBuf {
    let py_path = tmp.join("mock_lsp.py");
    fs::write(&py_path, MOCK_LSP_PY).unwrap();
    let wrapper = tmp.join("mock-ra.sh");
    let script = format!(
        "#!/bin/sh\nexec python3 {} {} {}\n",
        shell_quote(&py_path.to_string_lossy()),
        shell_quote(&log_file.to_string_lossy()),
        shell_quote(&dep_file.to_string_lossy())
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

fn write_mock_ast_grep(tmp: &Path) -> PathBuf {
    let path = tmp.join("mock-ast-grep.sh");
    fs::write(&path, MOCK_AST_GREP_SH).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct TestHarness {
    _tmp: TempDir,
    cache_dir: PathBuf,
    dep_file: PathBuf,
    log_file: PathBuf,
    store: ArtifactStore,
    manager: WorkspaceManager,
    client: Client,
    base_url: String,
    shutdown: CancellationToken,
    server_task: tokio::task::JoinHandle<()>,
}

impl TestHarness {
    async fn start(max_workspaces: usize, idle_timeout: Duration) -> Self {
        let tmp = TempDir::new().unwrap();
        let cache_dir = tmp.path().join("cache");
        fs::create_dir_all(&cache_dir).unwrap();
        // Do not pre-create cargo/registry/src so LspSession::start exercises lazy allow-root promotion.
        let dep_file = fs::canonicalize(&cache_dir)
            .unwrap()
            .join("cargo/registry/src/crate-1/lib.rs");

        let log_file = tmp.path().join("lsp.log");
        let mock_ra = write_mock_lsp_wrapper(tmp.path(), &log_file, &dep_file);
        let mock_sg = write_mock_ast_grep(tmp.path());

        let cfg = LspConfig {
            listen_addr: "127.0.0.1:0".to_string(),
            cache_dir: cache_dir.clone(),
            max_jobs: 2,
            idle_timeout,
            warm_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(10),
            diagnostic_timeout: Duration::from_secs(10),
            lru_high_water_pct: 99,
            max_workspaces,
            php_config_bin: "/nonexistent/php-config".to_string(),
            ast_grep_bin: mock_sg.to_string_lossy().into_owned(),
            allow_dependency_roots: vec![cache_dir.join("cargo/registry/src")],
            binaries: LspBinaries {
                rust_analyzer: mock_ra.to_string_lossy().into_owned(),
                gopls: "/nonexistent/gopls".to_string(),
                typescript_server: "/nonexistent/ts".to_string(),
                clangd: "/nonexistent/clangd".to_string(),
                sourcekit_lsp: "/nonexistent/sourcekit-lsp".to_string(),
            },
        };

        let store = ArtifactStore::in_memory();
        let metrics = Arc::new(MetricsRegistry::new());
        let manager = WorkspaceManager::new(store.clone(), cfg, Arc::clone(&metrics));
        let shutdown = CancellationToken::new();
        let router = build_router_with_shutdown(
            manager.clone(),
            metrics,
            "test".to_string(),
            shutdown.clone(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn({
            let shutdown = shutdown.clone();
            async move {
                let _ = axum::serve(listener, router)
                    .with_graceful_shutdown(shutdown.cancelled_owned())
                    .await;
            }
        });

        Self {
            _tmp: tmp,
            cache_dir,
            dep_file,
            log_file,
            store,
            manager,
            client: Client::new(),
            base_url: format!("http://{addr}"),
            shutdown,
            server_task,
        }
    }

    async fn put_snapshot(
        &self,
        review_id: &str,
        rev: i32,
        attempt: &str,
        files: Vec<(&str, &[u8])>,
    ) -> String {
        let key = ArtifactKey::revision_snapshot_attempt(review_id, rev, attempt).unwrap();
        let changed = files
            .iter()
            .filter(|(p, _)| p.ends_with(".rs"))
            .map(|(p, _)| RevisionChangedFile {
                path: (*p).to_string(),
                change_type: FileChangeType::Modified,
                ..Default::default()
            })
            .collect();
        let snapshot = RepoSnapshotInput {
            meta: RevisionSnapshotMeta {
                head_sha: format!("sha-{rev}-{attempt}"),
                changed_files: changed,
                ..Default::default()
            },
            repo_files: files
                .into_iter()
                .map(|(p, content)| SnapshotFileEntry {
                    rel_path: p.to_string(),
                    content: content.to_vec(),
                })
                .collect(),
            ..Default::default()
        };
        self.store
            .put_bytes_create(&key, pack_repo_snapshot_tar_zst(&snapshot).unwrap())
            .await
            .unwrap();
        key.to_string()
    }

    async fn prepare(
        &self,
        review_id: &str,
        revision: i32,
        snapshot_key: String,
    ) -> LspWorkspacePrepareResponse {
        self.client
            .post(format!("{}{LSP_PREPARE_WORKSPACE_PATH}", self.base_url))
            .json(&LspWorkspacePrepareRequest {
                review_id: review_id.to_string(),
                revision,
                snapshot_key,
                changed_files: vec!["src/lib.rs".to_string()],
                languages: vec!["rust".to_string()],
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    fn read_events(&self) -> Vec<Value> {
        fs::read_to_string(&self.log_file)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    async fn stop(self) {
        self.shutdown.cancel();
        self.manager.shutdown_all().await;
        let _ = self.server_task.await;
    }
}

async fn mcp_call(client: &Client, url: &str, body: Value) -> Value {
    let resp = client
        .post(url)
        .header("accept", "application/json, text/event-stream")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    resp.json().await.unwrap()
}

fn extract_tool_json(resp: &Value) -> Value {
    assert_eq!(
        resp.pointer("/result/isError").and_then(Value::as_bool),
        Some(false),
        "unexpected tool error: {resp}"
    );
    resp.pointer("/result/structuredContent")
        .cloned()
        .unwrap_or_else(|| {
            let text = resp
                .pointer("/result/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            serde_json::from_str(text).unwrap()
        })
}

fn parse_metric_value(text: &str, name: &str) -> Option<f64> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(name)
            && rest.starts_with(' ')
        {
            return rest.trim().parse::<f64>().ok();
        }
    }
    None
}

#[tokio::test]
async fn lsp_service_handles_prepare_mcp_tools_ast_search_sync_and_delete() {
    let h = TestHarness::start(4, Duration::from_secs(60)).await;
    let sibling_dir = h.cache_dir.join("workspaces/rev_other/repo");
    fs::create_dir_all(&sibling_dir).unwrap();
    let sibling_file = sibling_dir.join("secret.rs");
    fs::write(&sibling_file, "pub fn secret() {}\n").unwrap();

    let health = h
        .client
        .get(format!("{}/healthz", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), 200);

    let rev1_key = h
        .put_snapshot(
            "rev_1",
            1,
            "a1",
            vec![
                (
                    "Cargo.toml",
                    b"[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
                ),
                ("src/lib.rs", b"pub fn demo() {}\n"),
                ("src/old.rs", b"pub fn old() {}\n"),
                ("src/keep.rs", b"pub fn keep() {}\n"),
            ],
        )
        .await;
    let prep_resp = h.prepare("rev_1", 1, rev1_key).await;
    assert_eq!(prep_resp.workspace_id, "rev_1");
    assert_eq!(prep_resp.active_lsps.len(), 1);
    assert_eq!(prep_resp.active_lsps[0].server, "rust-analyzer");
    assert_eq!(prep_resp.active_lsps[0].state, LspServerState::Ready);
    assert_eq!(h.manager.reap_idle_lsps().await, 0);
    assert_eq!(h.manager.runtime_counts().await.running_servers, 1);

    let mcp_url = format!("{}/mcp/rev_1", h.base_url);
    let tools_resp = mcp_call(
        &h.client,
        &mcp_url,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }),
    )
    .await;
    let tool_names: Vec<&str> = tools_resp
        .pointer("/result/tools")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .collect();
    for expected in [
        "lsp_hover",
        "lsp_definition",
        "lsp_references",
        "lsp_implementations",
        "lsp_incoming_calls",
        "lsp_document_symbols",
        "lsp_expand_macro",
        "lsp_read_dependency_file",
        "ast_search",
    ] {
        assert!(tool_names.contains(&expected), "missing tool {expected}");
    }

    let hover = extract_tool_json(
        &mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "lsp_hover", "arguments": { "path": "src/lib.rs", "line": 1, "character": 8 } }
            }),
        )
        .await,
    );
    assert_eq!(hover["content"], "fn demo() -> usize");

    // Create the allowlisted dependency file after LspSession::start to test lazy promotion across calls.
    fs::create_dir_all(h.dep_file.parent().unwrap()).unwrap();
    fs::write(&h.dep_file, "pub fn dep_one() {}\npub fn dep_two() {}\n").unwrap();

    for call_id in [3, 18] {
        let defs = extract_tool_json(
            &mcp_call(
                &h.client,
                &mcp_url,
                json!({
                    "jsonrpc": "2.0", "id": call_id, "method": "tools/call",
                    "params": { "name": "lsp_definition", "arguments": { "path": "src/lib.rs", "line": 1, "character": 8 } }
                }),
            )
            .await,
        );
        assert_eq!(defs["locations"].as_array().unwrap().len(), 2);
        assert_eq!(defs["filtered_outside_allowlist"], 1);
        assert_eq!(defs["locations"][0]["path"], "src/lib.rs");
        assert_eq!(defs["locations"][1]["in_workspace"], false);
    }

    let refs = extract_tool_json(
        &mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "lsp_references", "arguments": { "path": "src/lib.rs", "line": 1, "character": 8, "include_declaration": true } }
            }),
        )
        .await,
    );
    assert_eq!(refs["total"], 2);

    let impls = extract_tool_json(
        &mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": { "name": "lsp_implementations", "arguments": { "path": "src/lib.rs", "line": 1, "character": 8 } }
            }),
        )
        .await,
    );
    assert_eq!(impls["locations"][0]["path"], "src/lib.rs");

    let callers = extract_tool_json(
        &mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                "params": { "name": "lsp_incoming_calls", "arguments": { "path": "src/lib.rs", "line": 1, "character": 8 } }
            }),
        )
        .await,
    );
    assert_eq!(callers["target_name"], "demo");
    assert_eq!(callers["callers"][0]["caller_name"], "main");
    assert_eq!(callers["callers"][0]["call_sites"], json!([1]));

    let syms = extract_tool_json(
        &mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": { "name": "lsp_document_symbols", "arguments": { "path": "src/lib.rs" } }
            }),
        )
        .await,
    );
    assert_eq!(syms["symbols"].as_array().unwrap().len(), 2);
    assert_eq!(syms["symbols"][1]["container"], "demo");

    let expanded = extract_tool_json(
        &mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": { "name": "lsp_expand_macro", "arguments": { "path": "src/lib.rs", "line": 1, "character": 1 } }
            }),
        )
        .await,
    );
    assert_eq!(expanded["expansion"], "fn expanded() {}");

    let ast = extract_tool_json(
        &mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 16, "method": "tools/call",
                "params": { "name": "ast_search", "arguments": { "pattern": "demo($A)", "language": "rust", "limit": 2 } }
            }),
        )
        .await,
    );
    assert_eq!(ast["truncated"], true);
    assert_eq!(ast["matches"].as_array().unwrap().len(), 2);
    assert_eq!(ast["matches"][0]["line"], 1);
    assert_eq!(ast["matches"][1]["column"], 3);

    let nm_file = h
        .cache_dir
        .join("workspaces/rev_1/repo/node_modules/pkg/index.js");
    fs::create_dir_all(nm_file.parent().unwrap()).unwrap();
    fs::write(&nm_file, "export const v = 42;\n").unwrap();

    let dep_slice = extract_tool_json(
        &mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                "params": { "name": "lsp_read_dependency_file", "arguments": { "path": h.dep_file.to_string_lossy(), "start_line": 1, "end_line": 2 } }
            }),
        )
        .await,
    );
    assert!(dep_slice["content"].as_str().unwrap().contains("dep_one"));

    let nm_slice = extract_tool_json(
        &mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": { "name": "lsp_read_dependency_file", "arguments": { "path": "node_modules/pkg/index.js", "start_line": 1, "end_line": 1 } }
            }),
        )
        .await,
    );
    assert_eq!(nm_slice["content"], "export const v = 42;");

    for bad_path in [
        "../secret.rs".to_string(),
        "/etc/passwd".to_string(),
        sibling_file.to_string_lossy().into_owned(),
    ] {
        let bad = mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": { "name": "lsp_read_dependency_file", "arguments": { "path": bad_path, "start_line": 1, "end_line": 1 } }
            }),
        )
        .await;
        assert_eq!(
            bad.pointer("/result/isError").and_then(Value::as_bool),
            Some(true)
        );
    }

    for bad_pos in [(0, 1), (1, 0)] {
        let invalid_pos = mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 14, "method": "tools/call",
                "params": { "name": "lsp_hover", "arguments": { "path": "src/lib.rs", "line": bad_pos.0, "character": bad_pos.1 } }
            }),
        )
        .await;
        assert_eq!(
            invalid_pos
                .pointer("/result/isError")
                .and_then(Value::as_bool),
            Some(true)
        );
        let msg = invalid_pos
            .pointer("/result/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(msg.contains(">= 1"), "unexpected error text: {msg}");
    }

    let non_rust_macro = mcp_call(
        &h.client,
        &mcp_url,
        json!({
            "jsonrpc": "2.0", "id": 15, "method": "tools/call",
            "params": { "name": "lsp_expand_macro", "arguments": { "path": "main.go", "line": 1, "character": 1 } }
        }),
    )
    .await;
    assert_eq!(
        non_rust_macro
            .pointer("/result/isError")
            .and_then(Value::as_bool),
        Some(true)
    );
    let macro_msg = non_rust_macro
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        macro_msg.contains("Rust"),
        "unexpected error text: {macro_msg}"
    );

    // Open src/old.rs before rev 2 deletes it.
    let _ = extract_tool_json(
        &mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 13, "method": "tools/call",
                "params": { "name": "lsp_hover", "arguments": { "path": "src/old.rs", "line": 1, "character": 1 } }
            }),
        )
        .await,
    );

    let rev2_key = h
        .put_snapshot(
            "rev_1",
            2,
            "a2",
            vec![
                (
                    "Cargo.toml",
                    b"[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
                ),
                ("src/lib.rs", b"pub fn demo() -> usize { 1 }\n"),
                ("src/keep.rs", b"pub fn keep() {}\n"),
            ],
        )
        .await;
    let prep2 = h.prepare("rev_1", 2, rev2_key).await;
    assert_eq!(prep2.revision, 2);
    assert!(nm_file.is_file());

    let metrics_text = h
        .client
        .get(format!("{}/metrics", h.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        parse_metric_value(&metrics_text, "krakozhia_lsp_workspaces_active"),
        Some(1.0)
    );
    assert_eq!(
        parse_metric_value(&metrics_text, "krakozhia_lsp_servers_running"),
        Some(1.0)
    );
    assert!(metrics_text.contains("krakozhia_lsp_prepare_total{outcome=\"ok\"} 2"));

    let del_resp: LspWorkspaceDeleteResponse = h
        .client
        .delete(format!("{}/internal/workspaces/rev_1", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(del_resp.removed);
    assert!(!h.cache_dir.join("workspaces/rev_1").exists());
    let after_del = mcp_call(
        &h.client,
        &mcp_url,
        json!({
            "jsonrpc": "2.0", "id": 17, "method": "tools/call",
            "params": { "name": "lsp_hover", "arguments": { "path": "src/lib.rs", "line": 1, "character": 1 } }
        }),
    )
    .await;
    assert_eq!(
        after_del
            .pointer("/result/isError")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(h.manager.runtime_counts().await.active_workspaces, 0);

    let events = h.read_events();
    let hover_pos = events
        .iter()
        .find(|e| e.get("method") == Some(&json!("textDocument/hover")))
        .and_then(|e| e.get("position"))
        .unwrap();
    assert_eq!(hover_pos, &json!({ "line": 0, "character": 7 }));

    let did_change = events
        .iter()
        .find(|e| e.get("method") == Some(&json!("textDocument/didChange")))
        .unwrap();
    assert_eq!(did_change["version"], 2);
    assert!(
        did_change["contentChanges"][0]["text"]
            .as_str()
            .unwrap()
            .contains("-> usize")
    );

    let watched = events
        .iter()
        .find(|e| e.get("method") == Some(&json!("workspace/didChangeWatchedFiles")))
        .and_then(|e| e["changes"].as_array())
        .unwrap();
    assert!(
        watched
            .iter()
            .any(|c| c["type"] == 2 && c["uri"].as_str().unwrap().ends_with("/src/lib.rs"))
    );
    assert!(
        watched
            .iter()
            .any(|c| c["type"] == 3 && c["uri"].as_str().unwrap().ends_with("/src/old.rs"))
    );

    let old_close_uri = events
        .iter()
        .find(|e| e.get("method") == Some(&json!("textDocument/didClose")))
        .and_then(|e| e.get("uri"))
        .and_then(Value::as_str)
        .unwrap();
    let old_open_uri = events
        .iter()
        .filter(|e| e.get("method") == Some(&json!("textDocument/didOpen")))
        .filter_map(|e| e.get("uri").and_then(Value::as_str))
        .find(|u| u.ends_with("/src/old.rs"))
        .unwrap();
    assert_eq!(old_close_uri, old_open_uri);
    assert!(
        events
            .iter()
            .any(|e| e.get("reply_id") == Some(&json!(9001)))
    );
    assert!(events.iter().any(
        |e| e.get("reply_id") == Some(&json!(9002)) && e.get("result") == Some(&json!([null]))
    ));
    assert!(
        events
            .iter()
            .any(|e| e.get("method") == Some(&json!("shutdown")))
    );
    assert!(
        events
            .iter()
            .any(|e| e.get("method") == Some(&json!("exit")))
    );

    let bad_mcp = h
        .client
        .post(format!("{}/mcp/-invalid", h.base_url))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_mcp.status(), 400);

    h.stop().await;
}

#[tokio::test]
async fn lsp_service_reaps_idle_servers_and_recovers_after_crash_and_manifest_change() {
    let h = TestHarness::start(4, Duration::from_secs(0)).await;
    let rev1_key = h
        .put_snapshot(
            "rev_life",
            1,
            "a1",
            vec![
                (
                    "Cargo.toml",
                    b"[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
                ),
                ("src/lib.rs", b"pub fn demo() {}\n"),
                ("src/crash.rs", b"pub fn boom() {}\n"),
            ],
        )
        .await;
    let _ = h.prepare("rev_life", 1, rev1_key).await;
    let first_pid = h.read_events()[0]["pid"].as_i64().unwrap();

    // Idle reap shuts down the server while leaving the workspace on disk.
    let reaped = h.manager.reap_idle_lsps().await;
    assert_eq!(reaped, 1);
    assert_eq!(h.manager.runtime_counts().await.running_servers, 0);

    // Concurrent cold MCP requests serialize behind session_start_locks and spawn one server.
    let mcp_url = format!("{}/mcp/rev_life", h.base_url);
    let hover_req = |id: i64| {
        mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": "lsp_hover", "arguments": { "path": "src/lib.rs", "line": 1, "character": 1 } }
            }),
        )
    };
    let (resp_a, resp_b) = tokio::join!(hover_req(1), hover_req(2));
    assert_eq!(extract_tool_json(&resp_a)["content"], "fn demo() -> usize");
    assert_eq!(extract_tool_json(&resp_b)["content"], "fn demo() -> usize");
    assert_eq!(h.manager.runtime_counts().await.running_servers, 1);
    let new_pids: std::collections::BTreeSet<i64> = h
        .read_events()
        .iter()
        .filter_map(|e| e["pid"].as_i64())
        .filter(|p| *p != first_pid)
        .collect();
    assert_eq!(new_pids.len(), 1, "expected single cold-started lsp pid");
    let second_pid = *new_pids.iter().next().unwrap();

    // Hovering src/crash.rs terminates the child; the next hover recovers cleanly.
    let crashed = mcp_call(
        &h.client,
        &mcp_url,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "lsp_hover", "arguments": { "path": "src/crash.rs", "line": 1, "character": 1 } }
        }),
    )
    .await;
    assert_eq!(
        crashed.pointer("/result/isError").and_then(Value::as_bool),
        Some(true)
    );

    let recovered = extract_tool_json(
        &mcp_call(
            &h.client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "lsp_hover", "arguments": { "path": "src/lib.rs", "line": 1, "character": 1 } }
            }),
        )
        .await,
    );
    assert_eq!(recovered["content"], "fn demo() -> usize");
    let third_pid = h
        .read_events()
        .iter()
        .filter_map(|e| e["pid"].as_i64())
        .find(|p| *p != first_pid && *p != second_pid)
        .expect("crash recovery must spawn new pid");

    // Editing Cargo.toml in rev 2 restarts the warm LSP session.
    let rev2_key = h
        .put_snapshot(
            "rev_life",
            2,
            "a2",
            vec![
                (
                    "Cargo.toml",
                    b"[package]\nname = \"demo\"\nversion = \"0.2.0\"\n",
                ),
                ("src/lib.rs", b"pub fn demo() {}\n"),
                ("src/crash.rs", b"pub fn boom() {}\n"),
            ],
        )
        .await;
    let _ = h.prepare("rev_life", 2, rev2_key).await;
    let events = h.read_events();
    assert!(events.iter().any(
        |e| e["pid"].as_i64() == Some(third_pid) && e.get("method") == Some(&json!("shutdown"))
    ));
    assert!(
        events
            .iter()
            .filter_map(|e| e["pid"].as_i64())
            .any(|p| p != first_pid && p != second_pid && p != third_pid)
    );

    h.stop().await;
}

#[tokio::test]
async fn lsp_service_loads_and_evicts_pre_restart_workspaces() {
    let h = TestHarness::start(2, Duration::from_secs(60)).await;
    let k1 = h
        .put_snapshot(
            "rev_old",
            1,
            "a1",
            vec![
                (
                    "Cargo.toml",
                    b"[package]\nname = \"a\"\nversion = \"0.1.0\"\n",
                ),
                ("src/lib.rs", b"pub fn a() {}\n"),
            ],
        )
        .await;
    let k2 = h
        .put_snapshot(
            "rev_new",
            1,
            "a1",
            vec![
                (
                    "Cargo.toml",
                    b"[package]\nname = \"b\"\nversion = \"0.1.0\"\n",
                ),
                ("src/lib.rs", b"pub fn b() {}\n"),
            ],
        )
        .await;
    let _ = h.prepare("rev_old", 1, k1).await;
    let _ = h.prepare("rev_new", 1, k2).await;
    let set_mtime = |id: &str, secs: u64| {
        let managed = h
            .cache_dir
            .join("workspaces")
            .join(id)
            .join("managed_files.json");
        let fh = fs::OpenOptions::new().write(true).open(managed).unwrap();
        fh.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    };
    set_mtime("rev_old", 1_000);
    set_mtime("rev_new", 2_000);
    let TestHarness {
        _tmp: keep_tmp,
        cache_dir,
        store,
        manager,
        shutdown,
        server_task,
        ..
    } = h;
    let cfg = manager.config().clone();
    shutdown.cancel();
    manager.shutdown_all().await;
    let _ = server_task.await;

    // Simulate process restart with a fresh WorkspaceManager scanning the same cache dir.
    let fresh_metrics = Arc::new(MetricsRegistry::new());
    let fresh_manager = WorkspaceManager::new(store.clone(), cfg, fresh_metrics);
    fresh_manager.load_existing_workspaces().await;
    assert_eq!(fresh_manager.runtime_counts().await.active_workspaces, 2);

    let k3 = ArtifactKey::revision_snapshot_attempt("rev_third", 1, "a1").unwrap();
    let snap3 = RepoSnapshotInput {
        meta: RevisionSnapshotMeta {
            head_sha: "sha3".to_string(),
            ..Default::default()
        },
        repo_files: vec![
            SnapshotFileEntry {
                rel_path: "Cargo.toml".to_string(),
                content: b"[package]\nname = \"c\"\nversion = \"0.1.0\"\n".to_vec(),
            },
            SnapshotFileEntry {
                rel_path: "src/lib.rs".to_string(),
                content: b"pub fn c() {}\n".to_vec(),
            },
        ],
        ..Default::default()
    };
    store
        .put_bytes_create(&k3, pack_repo_snapshot_tar_zst(&snap3).unwrap())
        .await
        .unwrap();

    fresh_manager
        .prepare(LspWorkspacePrepareRequest {
            review_id: "rev_third".to_string(),
            revision: 1,
            snapshot_key: k3.to_string(),
            changed_files: vec!["src/lib.rs".to_string()],
            languages: vec!["rust".to_string()],
        })
        .await
        .unwrap();
    assert_eq!(fresh_manager.runtime_counts().await.active_workspaces, 2);
    assert!(!cache_dir.join("workspaces/rev_old").exists());
    assert!(cache_dir.join("workspaces/rev_new").is_dir());
    assert!(cache_dir.join("workspaces/rev_third").is_dir());

    fresh_manager.shutdown_all().await;
    drop(keep_tmp);
}
