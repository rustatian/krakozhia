use std::fs;
use std::sync::{Arc, Mutex};

use krakozhia::{RunEnv, run};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Default)]
struct RecordedRequest {
    method: String,
    target: String,
    body: String,
}

#[derive(Clone)]
struct MockResponse {
    status: &'static str,
    body: String,
}

struct CliRunOutput {
    result: anyhow::Result<()>,
    stdout: String,
}

async fn spawn_mock_server<F>(handler: F) -> (String, Arc<Mutex<Vec<RecordedRequest>>>)
where
    F: Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("mock server addr");
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_task = Arc::clone(&recorded);
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let recorded_conn = Arc::clone(&recorded_task);
            let handler_conn = Arc::clone(&handler);
            tokio::spawn(async move {
                let _ = handle_mock_conn(stream, recorded_conn, handler_conn).await;
            });
        }
    });

    (format!("http://{addr}"), recorded)
}

async fn handle_mock_conn<F>(
    mut stream: TcpStream,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    handler: Arc<F>,
) -> std::io::Result<()>
where
    F: Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
{
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();

    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = v.trim().parse().unwrap_or(0);
        }
    }

    let mut body_bytes = buf[header_end..].to_vec();
    while body_bytes.len() < content_length {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        body_bytes.extend_from_slice(&tmp[..n]);
    }
    body_bytes.truncate(content_length);

    let req = RecordedRequest {
        method,
        target,
        body: String::from_utf8_lossy(&body_bytes).to_string(),
    };
    recorded.lock().expect("lock recorded").push(req.clone());

    let resp = handler(&req);
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp.status,
        resp.body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(resp.body.as_bytes()).await?;
    stream.flush().await
}

async fn run_cli(server_url: &str, args: &[&str]) -> CliRunOutput {
    let mut owned = vec!["--url".to_string(), server_url.to_string()];
    owned.extend(args.iter().map(|s| (*s).to_string()));
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let result = {
        let mut env = RunEnv {
            env_url: None,
            config_path: None,
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        run(&owned, &mut env).await
    };
    assert!(
        stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&stderr)
    );
    CliRunOutput {
        result,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
    }
}

fn sample_project_json(slug: &str, parent_slug: Option<&str>) -> Value {
    json!({
        "slug": slug,
        "name": "Krakozhia Core",
        "parent_slug": parent_slug,
        "description": "Review service",
        "repo_full_name": "rustatian/krakozhia",
        "metadata_json": {"tier": "core"},
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z"
    })
}

fn sample_doc_summary_json(id: &str) -> Value {
    json!({
        "id": id,
        "project_slug": "krakozhia",
        "kind": "doc",
        "title": "Hybrid Search Design",
        "source_ref": "docs/kb.md",
        "tags": ["rag", "rust"],
        "content_sha256": "abc123",
        "embedding_model": "gemini-embedding-2",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z"
    })
}

fn sample_doc_detail_json(id: &str, body_md: &str) -> Value {
    json!({
        "id": id,
        "project_slug": "krakozhia",
        "kind": "note",
        "title": "Hybrid Search Design",
        "source_ref": "docs/kb.md",
        "body_md": body_md,
        "tags": ["rag", "rust"],
        "content_sha256": "abc123",
        "embedding_model": "gemini-embedding-2",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-02T00:00:00Z"
    })
}

fn sample_benchmark_json(id: &str, commit_sha: &str, p99_ms: f64) -> Value {
    json!({
        "id": id,
        "project_slug": "krakozhia",
        "suite": "search",
        "name": "hybrid_top10",
        "commit_sha": commit_sha,
        "branch": "main",
        "env_label": "mac-m4",
        "metrics_json": {"p99_ms": p99_ms, "errors": 0},
        "params_json": {"limit": 10},
        "notes_md": "warm cache",
        "recorded_at": "2026-01-02T00:00:00Z"
    })
}

#[tokio::test]
async fn kb_projects_commands_send_expected_requests_and_format_output() {
    let (url, recorded) =
        spawn_mock_server(|req| match (req.method.as_str(), req.target.as_str()) {
            ("GET", "/api/v1/kb/projects?parent_slug=platform") => MockResponse {
                status: "200 OK",
                body: json!([sample_project_json("krakozhia", Some("platform"))]).to_string(),
            },
            ("GET", "/api/v1/kb/projects") => MockResponse {
                status: "200 OK",
                body: "[]".to_string(),
            },
            ("POST", "/api/v1/kb/projects") => MockResponse {
                status: "200 OK",
                body: sample_project_json("krakozhia", Some("platform")).to_string(),
            },
            ("DELETE", "/api/v1/kb/projects/krakozhia") => MockResponse {
                status: "204 No Content",
                body: String::new(),
            },
            _ => MockResponse {
                status: "404 Not Found",
                body: json!({"error": {"code": "not_found", "message": "unexpected route"}})
                    .to_string(),
            },
        })
        .await;

    let listed = run_cli(&url, &["kb", "projects", "list", "--parent", "platform"]).await;
    assert!(listed.result.is_ok(), "{:?}", listed.result);
    assert!(
        listed
            .stdout
            .contains("krakozhia\tKrakozhia Core\tparent=platform\trepo=rustatian/krakozhia"),
        "unexpected list stdout: {}",
        listed.stdout
    );

    let listed_empty_json = run_cli(&url, &["kb", "projects", "list", "--json"]).await;
    assert!(
        listed_empty_json.result.is_ok(),
        "{:?}",
        listed_empty_json.result
    );
    assert_eq!(listed_empty_json.stdout.trim(), "[]");

    let upserted = run_cli(
        &url,
        &[
            "kb",
            "projects",
            "upsert",
            "krakozhia",
            "--name",
            "Krakozhia Core",
            "--parent",
            "platform",
            "--description",
            "Review service",
            "--repo",
            "rustatian/krakozhia",
            "--metadata",
            r#"{"tier":"core"}"#,
            "--json",
        ],
    )
    .await;
    assert!(upserted.result.is_ok(), "{:?}", upserted.result);
    let saved: Value = serde_json::from_str(&upserted.stdout).expect("parse upsert json");
    assert_eq!(saved["slug"], "krakozhia");

    let deleted = run_cli(&url, &["kb", "projects", "delete", "krakozhia"]).await;
    assert!(deleted.result.is_ok(), "{:?}", deleted.result);
    assert!(deleted.stdout.contains("deleted kb project krakozhia"));

    let reqs = recorded.lock().expect("lock recorded").clone();
    assert_eq!(reqs.len(), 4);
    let upsert_body: Value = serde_json::from_str(&reqs[2].body).expect("parse upsert body");
    assert_eq!(
        upsert_body,
        json!({
            "slug": "krakozhia",
            "name": "Krakozhia Core",
            "parent_slug": "platform",
            "description": "Review service",
            "repo_full_name": "rustatian/krakozhia",
            "metadata_json": {"tier": "core"}
        })
    );
}

#[tokio::test]
async fn kb_docs_commands_handle_save_get_list_delete_and_warnings() {
    let tmp = TempDir::new().expect("create temp dir");
    let md_path = tmp.path().join("guide.md");
    fs::write(&md_path, "# Guide\n\nBody from file.\n").expect("write md file");
    let md_path_str = md_path.to_str().expect("utf8 path");

    let (url, recorded) = spawn_mock_server(|req| {
        if req.method == "POST" && req.target == "/api/v1/kb/docs" {
            let body: Value = serde_json::from_str(&req.body).expect("save body json");
            let doc_body = body["body_md"].as_str().unwrap_or_default();
            return MockResponse {
                status: "200 OK",
                body: json!({
                    "document": sample_doc_detail_json("doc-1", doc_body),
                    "chunk_count": 2,
                    "embedded_chunks": 0,
                    "warning": "embedding provider unavailable; stored lexical chunks only"
                })
                .to_string(),
            };
        }
        if req.method == "GET" && req.target == "/api/v1/kb/docs/doc-1" {
            return MockResponse {
                status: "200 OK",
                body: sample_doc_detail_json("doc-1", "Full document body.").to_string(),
            };
        }
        if req.method == "GET"
            && req.target == "/api/v1/kb/docs?project_slug=krakozhia&source_ref=docs%2Fkb.md&limit=1"
        {
            return MockResponse {
                status: "200 OK",
                body: json!([sample_doc_summary_json("doc-1")]).to_string(),
            };
        }
        if req.method == "GET"
            && req.target == "/api/v1/kb/docs?project_slug=krakozhia&source_ref=missing.md&limit=1"
        {
            return MockResponse {
                status: "200 OK",
                body: "[]".to_string(),
            };
        }
        if req.method == "GET"
            && req.target
                == "/api/v1/kb/docs?project_slug=krakozhia&include_parents=true&include_children=true&source_ref=docs%2Fkb.md&kind=note&tags=rag%2Crust&limit=5"
        {
            return MockResponse {
                status: "200 OK",
                body: json!([sample_doc_summary_json("doc-1")]).to_string(),
            };
        }
        if req.method == "DELETE" && req.target == "/api/v1/kb/docs/doc-1" {
            return MockResponse {
                status: "204 No Content",
                body: String::new(),
            };
        }
        MockResponse {
            status: "404 Not Found",
            body: json!({"error": {"code": "not_found", "message": format!("unexpected {} {}", req.method, req.target)}}).to_string(),
        }
    })
    .await;

    let saved_file = run_cli(
        &url,
        &[
            "kb",
            "docs",
            "save",
            "--project",
            "krakozhia",
            "--title",
            "Guide",
            "--kind",
            "note",
            "--source-ref",
            "docs/kb.md",
            "--tag",
            "Rust",
            "--tag",
            "rag",
            "--file",
            md_path_str,
        ],
    )
    .await;
    assert!(saved_file.result.is_ok(), "{:?}", saved_file.result);
    assert!(saved_file.stdout.contains("saved kb doc doc-1"));
    assert!(
        saved_file
            .stdout
            .contains("warning: embedding provider unavailable; stored lexical chunks only"),
        "missing warning in save stdout: {}",
        saved_file.stdout
    );

    let saved_body_json = run_cli(
        &url,
        &[
            "kb",
            "docs",
            "save",
            "--project",
            "krakozhia",
            "--title",
            "Inline",
            "--body",
            "Inline body text.",
            "--json",
        ],
    )
    .await;
    assert!(
        saved_body_json.result.is_ok(),
        "{:?}",
        saved_body_json.result
    );
    let save_json: Value = serde_json::from_str(&saved_body_json.stdout).expect("parse save json");
    assert_eq!(save_json["chunk_count"], 2);
    assert_eq!(
        save_json["warning"],
        "embedding provider unavailable; stored lexical chunks only"
    );

    let fetched_by_id = run_cli(&url, &["kb", "docs", "get", "doc-1"]).await;
    assert!(fetched_by_id.result.is_ok(), "{:?}", fetched_by_id.result);
    assert!(fetched_by_id.stdout.contains("Full document body."));

    let fetched_by_ref = run_cli(
        &url,
        &[
            "kb",
            "docs",
            "get",
            "--project",
            "krakozhia",
            "--source-ref",
            "docs/kb.md",
            "--json",
        ],
    )
    .await;
    assert!(fetched_by_ref.result.is_ok(), "{:?}", fetched_by_ref.result);
    let doc_json: Value = serde_json::from_str(&fetched_by_ref.stdout).expect("parse doc json");
    assert_eq!(doc_json["id"], "doc-1");
    assert_eq!(doc_json["body_md"], "Full document body.");

    let missing_ref = run_cli(
        &url,
        &[
            "kb",
            "docs",
            "get",
            "--project",
            "krakozhia",
            "--source-ref",
            "missing.md",
        ],
    )
    .await;
    let err = missing_ref.result.expect_err("expected not found error");
    assert!(err.to_string().contains("document not found"), "{err}");

    let listed = run_cli(
        &url,
        &[
            "kb",
            "docs",
            "list",
            "--project",
            "krakozhia",
            "--include-parents",
            "--include-children",
            "--source-ref",
            "docs/kb.md",
            "--kind",
            "note",
            "--tag",
            "rust",
            "--tag",
            "RAG",
            "--limit",
            "5",
        ],
    )
    .await;
    assert!(listed.result.is_ok(), "{:?}", listed.result);
    assert!(listed.stdout.contains("doc-1\tkrakozhia\tdoc\tdocs/kb.md"));

    let deleted = run_cli(&url, &["kb", "docs", "delete", "doc-1"]).await;
    assert!(deleted.result.is_ok(), "{:?}", deleted.result);
    assert!(deleted.stdout.contains("deleted kb doc doc-1"));

    let reqs = recorded.lock().expect("lock recorded").clone();
    let save_req_body: Value = serde_json::from_str(&reqs[0].body).expect("parse first save body");
    assert_eq!(save_req_body["kind"], "note");
    assert_eq!(save_req_body["tags"], json!(["rag", "rust"]));
    assert_eq!(save_req_body["body_md"], "# Guide\n\nBody from file.\n");
}

#[tokio::test]
async fn kb_search_encodes_query_params_and_surfaces_warning() {
    let expected_target = "/api/v1/kb/search?q=rust%20%26%20borrow%20rules&project_slug=krakozhia&include_parents=true&include_children=true&kind=doc&tags=api%2Crust&limit=3";
    let (url, recorded) = spawn_mock_server(move |req| {
        if req.method == "GET" && req.target == expected_target {
            return MockResponse {
                status: "200 OK",
                body: json!({
                    "hits": [{
                        "doc_id": "doc-9",
                        "project_slug": "krakozhia",
                        "kind": "doc",
                        "title": "Borrowing",
                        "source_ref": "docs/borrow.md",
                        "tags": ["api", "rust"],
                        "heading": "Rules",
                        "excerpt": "Prefer &str over String.",
                        "score": 0.9123,
                        "updated_at": "2026-01-02T00:00:00Z"
                    }],
                    "used_embeddings": false,
                    "warning": "fell back to lexical search"
                })
                .to_string(),
            };
        }
        MockResponse {
            status: "404 Not Found",
            body: json!({"error": {"code": "not_found", "message": req.target}}).to_string(),
        }
    })
    .await;

    let args = [
        "kb",
        "search",
        "rust & borrow rules",
        "--project",
        "krakozhia",
        "--include-parents",
        "--include-children",
        "--kind",
        "doc",
        "--tag",
        "rust",
        "--tag",
        "api",
        "--limit",
        "3",
    ];

    let human = run_cli(&url, &args).await;
    assert!(human.result.is_ok(), "{:?}", human.result);
    assert!(
        human
            .stdout
            .contains("warning: fell back to lexical search"),
        "missing warning: {}",
        human.stdout
    );
    assert!(
        human
            .stdout
            .contains("[0.9123] krakozhia/doc Borrowing (doc=doc-9, source_ref=docs/borrow.md)"),
        "unexpected hit header: {}",
        human.stdout
    );
    assert!(human.stdout.contains("heading: Rules"));
    assert!(human.stdout.contains("Prefer &str over String."));

    let json_args = [
        "kb",
        "search",
        "rust & borrow rules",
        "--project",
        "krakozhia",
        "--include-parents",
        "--include-children",
        "--kind",
        "doc",
        "--tag",
        "rust",
        "--tag",
        "api",
        "--limit",
        "3",
        "--json",
    ];
    let as_json = run_cli(&url, &json_args).await;
    assert!(as_json.result.is_ok(), "{:?}", as_json.result);
    let parsed: Value = serde_json::from_str(&as_json.stdout).expect("parse search json");
    assert_eq!(parsed["used_embeddings"], false);
    assert_eq!(parsed["warning"], "fell back to lexical search");
    assert_eq!(recorded.lock().expect("lock recorded").len(), 2);
}

#[tokio::test]
async fn kb_bench_commands_record_list_and_compare() {
    let (url, recorded) = spawn_mock_server(|req| match (req.method.as_str(), req.target.as_str()) {
        ("POST", "/api/v1/kb/benchmarks") => MockResponse {
            status: "200 OK",
            body: sample_benchmark_json("bench-2", "def456", 12.5).to_string(),
        },
        (
            "GET",
            "/api/v1/kb/benchmarks?project_slug=krakozhia&suite=search&name=hybrid_top10&commit_sha=def456&env_label=mac-m4&limit=10",
        ) => MockResponse {
            status: "200 OK",
            body: json!({
                "benchmarks": [sample_benchmark_json("bench-2", "def456", 12.5)]
            })
            .to_string(),
        },
        (
            "GET",
            "/api/v1/kb/benchmarks/compare?project_slug=krakozhia&suite=search&baseline_id=bench-1&limit=5",
        ) => MockResponse {
            status: "200 OK",
            body: json!({
                "benchmarks": [sample_benchmark_json("bench-2", "def456", 12.5)],
                "baseline": sample_benchmark_json("bench-1", "abc123", 10.0),
                "comparisons": [{
                    "benchmark_id": "bench-2",
                    "deltas": [
                        {"metric": "errors", "baseline": 0.0, "current": 0.0, "delta": 0.0},
                        {"metric": "p99_ms", "baseline": 10.0, "current": 12.5, "delta": 2.5, "delta_pct": 25.0}
                    ]
                }]
            })
            .to_string(),
        },
        (
            "GET",
            "/api/v1/kb/benchmarks/compare?project_slug=krakozhia&baseline_commit_sha=abc123",
        ) => MockResponse {
            status: "200 OK",
            body: json!({
                "benchmarks": [sample_benchmark_json("bench-2", "def456", 12.5)],
                "baseline": sample_benchmark_json("bench-1", "abc123", 10.0),
                "comparisons": []
            })
            .to_string(),
        },
        _ => MockResponse {
            status: "404 Not Found",
            body: json!({"error": {"code": "not_found", "message": req.target}}).to_string(),
        },
    })
    .await;

    let recorded_out = run_cli(
        &url,
        &[
            "kb",
            "bench",
            "record",
            "--project",
            "krakozhia",
            "--suite",
            "search",
            "--name",
            "hybrid_top10",
            "--metrics",
            r#"{"p99_ms":12.5,"errors":0}"#,
            "--commit",
            "def456",
            "--branch",
            "main",
            "--env",
            "mac-m4",
            "--params",
            r#"{"limit":10}"#,
            "--notes",
            "warm cache",
        ],
    )
    .await;
    assert!(recorded_out.result.is_ok(), "{:?}", recorded_out.result);
    assert!(
        recorded_out
            .stdout
            .contains("recorded kb benchmark bench-2")
    );

    let listed = run_cli(
        &url,
        &[
            "kb",
            "bench",
            "list",
            "--project",
            "krakozhia",
            "--suite",
            "search",
            "--name",
            "hybrid_top10",
            "--commit",
            "def456",
            "--env",
            "mac-m4",
            "--limit",
            "10",
        ],
    )
    .await;
    assert!(listed.result.is_ok(), "{:?}", listed.result);
    assert!(
        listed
            .stdout
            .contains("bench-2\tsearch\thybrid_top10\tcommit=def456\tenv=mac-m4")
    );

    let compared_id = run_cli(
        &url,
        &[
            "kb",
            "bench",
            "compare",
            "--project",
            "krakozhia",
            "--suite",
            "search",
            "--baseline-id",
            "bench-1",
            "--limit",
            "5",
        ],
    )
    .await;
    assert!(compared_id.result.is_ok(), "{:?}", compared_id.result);
    assert!(
        compared_id
            .stdout
            .contains("baseline: bench-1\tsearch\thybrid_top10\tcommit=abc123")
    );
    assert!(
        compared_id
            .stdout
            .contains("errors: 0 -> 0 (delta=+0.0000, n/a)")
    );
    assert!(
        compared_id
            .stdout
            .contains("p99_ms: 10 -> 12.5 (delta=+2.5000, +25.00%)")
    );

    let compared_commit = run_cli(
        &url,
        &[
            "kb",
            "bench",
            "compare",
            "--project",
            "krakozhia",
            "--baseline-commit",
            "abc123",
            "--json",
        ],
    )
    .await;
    assert!(
        compared_commit.result.is_ok(),
        "{:?}",
        compared_commit.result
    );
    let parsed: Value = serde_json::from_str(&compared_commit.stdout).expect("parse compare json");
    assert_eq!(parsed["baseline"]["id"], "bench-1");

    let reqs = recorded.lock().expect("lock recorded").clone();
    assert_eq!(reqs.len(), 4);
    let post_body: Value = serde_json::from_str(&reqs[0].body).expect("parse bench post body");
    assert_eq!(
        post_body,
        json!({
            "project_slug": "krakozhia",
            "suite": "search",
            "name": "hybrid_top10",
            "metrics_json": {"p99_ms": 12.5, "errors": 0},
            "commit_sha": "def456",
            "branch": "main",
            "env_label": "mac-m4",
            "params_json": {"limit": 10},
            "notes_md": "warm cache"
        })
    );
}

#[tokio::test]
async fn kb_validation_errors_fail_before_network_requests() {
    let (url, recorded) = spawn_mock_server(|_| MockResponse {
        status: "500 Internal Server Error",
        body: String::new(),
    })
    .await;

    let cases: &[(&str, &[&str], &str)] = &[
        (
            "docs_save_both_file_and_body",
            &[
                "kb",
                "docs",
                "save",
                "--project",
                "p",
                "--title",
                "t",
                "--file",
                "a.md",
                "--body",
                "hi",
            ],
            "either --file or --body, not both",
        ),
        (
            "docs_save_neither_file_nor_body",
            &["kb", "docs", "save", "--project", "p", "--title", "t"],
            "either --file or --body is required",
        ),
        (
            "docs_save_empty_body",
            &[
                "kb",
                "docs",
                "save",
                "--project",
                "p",
                "--title",
                "t",
                "--body",
                "   ",
            ],
            "document body must not be empty",
        ),
        (
            "docs_save_invalid_kind",
            &[
                "kb",
                "docs",
                "save",
                "--project",
                "p",
                "--title",
                "t",
                "--kind",
                "wiki",
                "--body",
                "hi",
            ],
            "invalid kb document kind: wiki",
        ),
        (
            "docs_get_missing_selector",
            &["kb", "docs", "get"],
            "pass either <id> or both --project and --source-ref",
        ),
        (
            "docs_get_only_project",
            &["kb", "docs", "get", "--project", "p"],
            "pass either <id> or both --project and --source-ref",
        ),
        (
            "docs_get_only_source_ref",
            &["kb", "docs", "get", "--source-ref", "a.md"],
            "pass either <id> or both --project and --source-ref",
        ),
        (
            "docs_get_mixed_id_and_ref",
            &[
                "kb",
                "docs",
                "get",
                "doc-1",
                "--project",
                "p",
                "--source-ref",
                "a.md",
            ],
            "pass either <id> or --project with --source-ref, not both",
        ),
        (
            "docs_list_invalid_kind",
            &["kb", "docs", "list", "--kind", "memo"],
            "invalid kb document kind: memo",
        ),
        (
            "search_empty_query",
            &["kb", "search", "   "],
            "search query must not be empty",
        ),
        (
            "search_invalid_kind",
            &["kb", "search", "rust", "--kind", "memo"],
            "invalid kb document kind: memo",
        ),
        (
            "projects_upsert_invalid_metadata_json",
            &[
                "kb",
                "projects",
                "upsert",
                "p",
                "--name",
                "P",
                "--metadata",
                "{bad",
            ],
            "parse metadata_json as JSON",
        ),
        (
            "projects_upsert_non_object_metadata",
            &[
                "kb",
                "projects",
                "upsert",
                "p",
                "--name",
                "P",
                "--metadata",
                "[1,2]",
            ],
            "metadata_json must be a JSON object",
        ),
        (
            "bench_record_invalid_metrics_json",
            &[
                "kb",
                "bench",
                "record",
                "--project",
                "p",
                "--suite",
                "s",
                "--name",
                "n",
                "--metrics",
                "{bad",
            ],
            "parse metrics_json as JSON",
        ),
        (
            "bench_record_empty_metrics_object",
            &[
                "kb",
                "bench",
                "record",
                "--project",
                "p",
                "--suite",
                "s",
                "--name",
                "n",
                "--metrics",
                "{}",
            ],
            "metrics_json must not be empty",
        ),
        (
            "bench_record_non_object_params",
            &[
                "kb",
                "bench",
                "record",
                "--project",
                "p",
                "--suite",
                "s",
                "--name",
                "n",
                "--metrics",
                r#"{"p50":1}"#,
                "--params",
                "42",
            ],
            "params_json must be a JSON object",
        ),
        (
            "bench_compare_missing_baseline",
            &["kb", "bench", "compare", "--project", "p"],
            "either --baseline-id or --baseline-commit is required",
        ),
        (
            "bench_compare_both_baselines",
            &[
                "kb",
                "bench",
                "compare",
                "--project",
                "p",
                "--baseline-id",
                "b1",
                "--baseline-commit",
                "abc",
            ],
            "either --baseline-id or --baseline-commit, not both",
        ),
    ];

    for (name, args, want_err) in cases {
        let out = run_cli(&url, args).await;
        let err = out
            .result
            .expect_err(&format!("case {name} should fail validation"));
        assert!(
            err.to_string().contains(want_err),
            "case {name}: expected error containing {want_err:?}, got {err:?}"
        );
    }

    assert!(
        recorded.lock().expect("lock recorded").is_empty(),
        "validation errors must not issue HTTP requests"
    );
}

#[tokio::test]
async fn kb_help_lists_all_subcommand_groups() {
    let args = vec!["kb".to_string(), "--help".to_string()];
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let res = {
        let mut env = RunEnv {
            env_url: None,
            config_path: None,
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        run(&args, &mut env).await
    };
    assert!(res.is_ok(), "{res:?}");
    let out = String::from_utf8_lossy(&stdout);
    assert!(out.contains("projects"), "missing projects in help: {out}");
    assert!(out.contains("docs"), "missing docs in help: {out}");
    assert!(out.contains("search"), "missing search in help: {out}");
    assert!(out.contains("bench"), "missing bench in help: {out}");
    assert!(stderr.is_empty());
}
