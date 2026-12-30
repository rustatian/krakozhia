//! End-to-end HTTP, MCP, mock LSP, and incremental sync tests for `krakozhia-lsp`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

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
import sys

log_path = sys.argv[1]
dep_path = sys.argv[2]
dep_uri = "file://" + dep_path

def log(entry):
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

    log({"method": method, "uri": (params.get("textDocument") or {}).get("uri")})

    if method == "initialize":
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
        send({"jsonrpc": "2.0", "id": msg_id, "result": {"contents": {"kind": "markdown", "value": "fn demo() -> usize"}}})
    elif method == "textDocument/definition":
        uri = params["textDocument"]["uri"]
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

fn python3_path() -> &'static str {
    if Path::new("/opt/homebrew/bin/python3").is_file() {
        "/opt/homebrew/bin/python3"
    } else {
        "python3"
    }
}

fn write_mock_lsp_wrapper(tmp: &Path, log_file: &Path, dep_file: &Path) -> PathBuf {
    let py_path = tmp.join("mock_lsp.py");
    fs::write(&py_path, MOCK_LSP_PY).unwrap();
    let wrapper = tmp.join("mock-ra.sh");
    let canon_dep = fs::canonicalize(dep_file).unwrap();
    let script = format!(
        "#!/bin/sh\nexec {} {} {} {}\n",
        python3_path(),
        py_path.display(),
        log_file.display(),
        canon_dep.display()
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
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

#[tokio::test]
async fn lsp_service_handles_prepare_mcp_tools_incremental_sync_and_delete() {
    let tmp = TempDir::new().unwrap();
    let cache_dir = tmp.path().join("cache");
    let dep_root = cache_dir.join("cargo/registry/src/crate-1");
    fs::create_dir_all(&dep_root).unwrap();
    let dep_file = dep_root.join("lib.rs");
    fs::write(&dep_file, "pub fn dep_one() {}\npub fn dep_two() {}\n").unwrap();

    let sibling_dir = cache_dir.join("workspaces/rev_other/repo");
    fs::create_dir_all(&sibling_dir).unwrap();
    let sibling_file = sibling_dir.join("secret.rs");
    fs::write(&sibling_file, "pub fn secret() {}\n").unwrap();

    let log_file = tmp.path().join("lsp.log");
    let mock_ra = write_mock_lsp_wrapper(tmp.path(), &log_file, &dep_file);

    let cfg = LspConfig {
        listen_addr: "127.0.0.1:0".to_string(),
        cache_dir: cache_dir.clone(),
        max_jobs: 2,
        idle_timeout: Duration::from_secs(60),
        warm_timeout: Duration::from_secs(10),
        request_timeout: Duration::from_secs(10),
        diagnostic_timeout: Duration::from_secs(10),
        lru_high_water_pct: 99,
        max_workspaces: 4,
        php_config_bin: "/nonexistent/php-config".to_string(),
        ast_grep_bin: "ast-grep".to_string(),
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

    let base_url = format!("http://{addr}");
    let client = Client::new();

    let health = client
        .get(format!("{base_url}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), 200);

    let rev1_key = ArtifactKey::revision_snapshot_attempt("rev_1", 1, "a1").unwrap();
    let rev1_snapshot = RepoSnapshotInput {
        meta: RevisionSnapshotMeta {
            head_sha: "sha1".to_string(),
            changed_files: vec![RevisionChangedFile {
                path: "src/lib.rs".to_string(),
                change_type: FileChangeType::Added,
                ..Default::default()
            }],
            ..Default::default()
        },
        repo_files: vec![
            SnapshotFileEntry {
                rel_path: "Cargo.toml".to_string(),
                content: b"[package]\nname = \"demo\"\nversion = \"0.1.0\"\n".to_vec(),
            },
            SnapshotFileEntry {
                rel_path: "src/lib.rs".to_string(),
                content: b"pub fn demo() {}\n".to_vec(),
            },
            SnapshotFileEntry {
                rel_path: "src/old.rs".to_string(),
                content: b"pub fn old() {}\n".to_vec(),
            },
            SnapshotFileEntry {
                rel_path: "src/keep.rs".to_string(),
                content: b"pub fn keep() {}\n".to_vec(),
            },
        ],
        ..Default::default()
    };
    store
        .put_bytes_create(
            &rev1_key,
            pack_repo_snapshot_tar_zst(&rev1_snapshot).unwrap(),
        )
        .await
        .unwrap();

    let prep_resp: LspWorkspacePrepareResponse = client
        .post(format!("{base_url}{LSP_PREPARE_WORKSPACE_PATH}"))
        .json(&LspWorkspacePrepareRequest {
            review_id: "rev_1".to_string(),
            revision: 1,
            snapshot_key: rev1_key.to_string(),
            changed_files: vec!["src/lib.rs".to_string()],
            languages: vec!["rust".to_string()],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prep_resp.workspace_id, "rev_1");
    assert_eq!(prep_resp.active_lsps.len(), 1);
    assert_eq!(prep_resp.active_lsps[0].server, "rust-analyzer");
    assert_eq!(prep_resp.active_lsps[0].state, LspServerState::Ready);

    let mcp_url = format!("{base_url}/mcp/rev_1");
    let tools_resp = mcp_call(
        &client,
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
            &client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "lsp_hover", "arguments": { "path": "src/lib.rs", "line": 1, "character": 8 } }
            }),
        )
        .await,
    );
    assert_eq!(hover["content"], "fn demo() -> usize");

    let defs = extract_tool_json(
        &mcp_call(
            &client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "lsp_definition", "arguments": { "path": "src/lib.rs", "line": 1, "character": 8 } }
            }),
        )
        .await,
    );
    assert_eq!(defs["locations"].as_array().unwrap().len(), 2);
    assert_eq!(defs["filtered_outside_allowlist"], 1);
    assert_eq!(defs["locations"][0]["path"], "src/lib.rs");
    assert_eq!(defs["locations"][1]["in_workspace"], false);

    let refs = extract_tool_json(
        &mcp_call(
            &client,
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
            &client,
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
            &client,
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
            &client,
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
            &client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 8, "method": "tools/call",
                "params": { "name": "lsp_expand_macro", "arguments": { "path": "src/lib.rs", "line": 1, "character": 1 } }
            }),
        )
        .await,
    );
    assert_eq!(expanded["expansion"], "fn expanded() {}");

    // Pre-create untracked node_modules inside workspace before rev 2 sync.
    let nm_file = cache_dir.join("workspaces/rev_1/repo/node_modules/pkg/index.js");
    fs::create_dir_all(nm_file.parent().unwrap()).unwrap();
    fs::write(&nm_file, "export const v = 42;\n").unwrap();

    let dep_slice = extract_tool_json(
        &mcp_call(
            &client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                "params": { "name": "lsp_read_dependency_file", "arguments": { "path": dep_file.to_string_lossy(), "start_line": 1, "end_line": 2 } }
            }),
        )
        .await,
    );
    assert!(dep_slice["content"].as_str().unwrap().contains("dep_one"));

    let nm_slice = extract_tool_json(
        &mcp_call(
            &client,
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
            &client,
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

    let zero_line = mcp_call(
        &client,
        &mcp_url,
        json!({
            "jsonrpc": "2.0", "id": 12, "method": "tools/call",
            "params": { "name": "lsp_hover", "arguments": { "path": "src/lib.rs", "line": 0, "character": 1 } }
        }),
    )
    .await;
    assert_eq!(
        zero_line
            .pointer("/result/isError")
            .and_then(Value::as_bool),
        Some(true)
    );

    let non_rust_macro = mcp_call(
        &client,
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
    assert!(
        non_rust_macro
            .pointer("/result/content/0/text")
            .and_then(Value::as_str)
            .is_some_and(|s| s.contains("Rust"))
    );

    // Open src/old.rs via hover so rev 2 deletion triggers textDocument/didClose.
    let _ = extract_tool_json(
        &mcp_call(
            &client,
            &mcp_url,
            json!({
                "jsonrpc": "2.0", "id": 13, "method": "tools/call",
                "params": { "name": "lsp_hover", "arguments": { "path": "src/old.rs", "line": 1, "character": 1 } }
            }),
        )
        .await,
    );

    // Revision 2: modify src/lib.rs, delete src/old.rs, keep src/keep.rs unchanged.
    let rev2_key = ArtifactKey::revision_snapshot_attempt("rev_1", 2, "a2").unwrap();
    let rev2_snapshot = RepoSnapshotInput {
        meta: RevisionSnapshotMeta {
            head_sha: "sha2".to_string(),
            changed_files: vec![RevisionChangedFile {
                path: "src/lib.rs".to_string(),
                change_type: FileChangeType::Modified,
                ..Default::default()
            }],
            ..Default::default()
        },
        repo_files: vec![
            SnapshotFileEntry {
                rel_path: "Cargo.toml".to_string(),
                content: b"[package]\nname = \"demo\"\nversion = \"0.1.0\"\n".to_vec(),
            },
            SnapshotFileEntry {
                rel_path: "src/lib.rs".to_string(),
                content: b"pub fn demo() -> usize { 1 }\n".to_vec(),
            },
            SnapshotFileEntry {
                rel_path: "src/keep.rs".to_string(),
                content: b"pub fn keep() {}\n".to_vec(),
            },
        ],
        ..Default::default()
    };
    store
        .put_bytes_create(
            &rev2_key,
            pack_repo_snapshot_tar_zst(&rev2_snapshot).unwrap(),
        )
        .await
        .unwrap();

    let prep2: LspWorkspacePrepareResponse = client
        .post(format!("{base_url}{LSP_PREPARE_WORKSPACE_PATH}"))
        .json(&LspWorkspacePrepareRequest {
            review_id: "rev_1".to_string(),
            revision: 2,
            snapshot_key: rev2_key.to_string(),
            changed_files: vec!["src/lib.rs".to_string()],
            languages: vec!["rust".to_string()],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prep2.revision, 2);
    assert!(nm_file.is_file());

    let metrics_text = client
        .get(format!("{base_url}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(metrics_text.contains("krakozhia_lsp_prepare_total"));
    assert!(metrics_text.contains("krakozhia_lsp_tool_calls_total"));

    let del_resp: LspWorkspaceDeleteResponse = client
        .delete(format!("{base_url}/internal/workspaces/rev_1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(del_resp.removed);
    assert!(!cache_dir.join("workspaces/rev_1").exists());

    let after_del = mcp_call(
        &client,
        &mcp_url,
        json!({
            "jsonrpc": "2.0", "id": 14, "method": "tools/call",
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

    let bad_mcp = client
        .post(format!("{base_url}/mcp/-invalid"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_mcp.status(), 400);

    let log_raw = fs::read_to_string(&log_file).unwrap();
    let events: Vec<Value> = log_raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        events
            .iter()
            .any(|e| e.get("reply_id") == Some(&json!(9001)))
    );
    assert!(events.iter().any(|e| {
        e.get("reply_id") == Some(&json!(9002)) && e.get("result") == Some(&json!([null]))
    }));
    let methods: Vec<&str> = events
        .iter()
        .filter_map(|e| e.get("method").and_then(Value::as_str))
        .collect();
    for required in [
        "initialize",
        "textDocument/didChange",
        "textDocument/didClose",
        "workspace/didChangeWatchedFiles",
        "shutdown",
        "exit",
    ] {
        assert!(
            methods.contains(&required),
            "missing LSP event {required} in {methods:?}"
        );
    }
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

    shutdown.cancel();
    manager.shutdown_all().await;
    let _ = server_task.await;
}
