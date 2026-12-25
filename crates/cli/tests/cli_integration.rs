use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use krakozhia::gitdiff::{ReviewOptions, collect_review_snapshot};
use krakozhia::{RunEnv, run};
use krakozhia_api::types::{FileChangeType, MAX_REVIEW_FILE_BYTES, SnapshotOrigin};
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
    content_type: &'static str,
    body: String,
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
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp.status,
        resp.content_type,
        resp.body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(resp.body.as_bytes()).await?;
    stream.flush().await
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_test_repo() -> TempDir {
    let tmp = TempDir::new().expect("create temp repo");
    run_git(tmp.path(), &["init", "-b", "main"]);
    run_git(tmp.path(), &["config", "user.name", "Test User"]);
    run_git(tmp.path(), &["config", "user.email", "test@example.com"]);
    fs::write(tmp.path().join("README.md"), "hello\n").expect("write readme");
    run_git(tmp.path(), &["add", "README.md"]);
    run_git(tmp.path(), &["commit", "-m", "initial commit"]);
    tmp
}

fn write_skill(root: &Path, name: &str, description: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("create skill dir");
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n"),
    )
    .expect("write SKILL.md");
}

async fn run_cli(
    args: &[&str],
    config_path: Option<&Path>,
) -> (anyhow::Result<()>, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let result = {
        let mut env = RunEnv {
            env_url: None,
            config_path,
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        run(&owned, &mut env).await
    };
    (
        result,
        String::from_utf8_lossy(&stdout).to_string(),
        String::from_utf8_lossy(&stderr).to_string(),
    )
}

#[tokio::test]
async fn gitdiff_collects_committed_range_and_working_tree_and_omits_lockfile_binary_too_large() {
    let repo = init_test_repo();
    let base_sha = run_git(repo.path(), &["rev-parse", "HEAD"]);

    run_git(repo.path(), &["checkout", "-b", "feat/snapshot"]);
    fs::write(repo.path().join("app.rs"), "fn main() {}\n").expect("write app.rs");
    fs::write(repo.path().join("Cargo.lock"), "version = 4\n").expect("write Cargo.lock");
    fs::write(repo.path().join("bin.dat"), b"abc\0def").expect("write bin.dat");
    let oversized = "x".repeat(MAX_REVIEW_FILE_BYTES + 1);
    fs::write(repo.path().join("big.txt"), &oversized).expect("write big.txt");
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "feat: add snapshot files"]);
    let head_sha = run_git(repo.path(), &["rev-parse", "HEAD"]);

    let committed = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        range: Some(format!("{base_sha}..{head_sha}")),
        ..Default::default()
    })
    .await
    .expect("collect committed range snapshot");

    assert_eq!(committed.snapshot_origin, SnapshotOrigin::Commit);
    let by_path: HashMap<&str, _> = committed
        .files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    assert_eq!(by_path["app.rs"].omitted_reason, "");
    assert_eq!(by_path["app.rs"].after_content, "fn main() {}\n");
    assert!(by_path["app.rs"].unified_diff.contains("+++ b/app.rs"));
    assert_eq!(by_path["Cargo.lock"].omitted_reason, "lockfile");
    assert_eq!(by_path["bin.dat"].omitted_reason, "binary");
    assert_eq!(by_path["big.txt"].omitted_reason, "too_large");

    fs::write(repo.path().join("README.md"), "updated\n").expect("modify readme");
    fs::write(repo.path().join("untracked.rs"), "pub fn hi() {}\n").expect("write untracked");
    let wt = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        working_tree: true,
        base: Some("main".to_string()),
        ..Default::default()
    })
    .await
    .expect("collect working tree snapshot");

    assert_eq!(wt.snapshot_origin, SnapshotOrigin::WorkingTree);
    let wt_by_path: HashMap<&str, _> = wt.files.iter().map(|f| (f.path.as_str(), f)).collect();
    assert_eq!(
        wt_by_path["README.md"].change_type,
        FileChangeType::Modified
    );
    assert_eq!(wt_by_path["README.md"].after_content, "updated\n");
    assert_eq!(
        wt_by_path["untracked.rs"].change_type,
        FileChangeType::Added
    );
    assert_eq!(wt_by_path["untracked.rs"].after_content, "pub fn hi() {}\n");
    assert_eq!(wt_by_path["Cargo.lock"].omitted_reason, "lockfile");
    assert_eq!(wt_by_path["bin.dat"].omitted_reason, "binary");
    assert_eq!(wt_by_path["big.txt"].omitted_reason, "too_large");
}

#[tokio::test]
async fn gitdiff_blocks_secret_in_changed_file_before_upload() {
    let repo = init_test_repo();
    run_git(repo.path(), &["checkout", "-b", "feat/secret"]);
    let fake_token = concat!("ghp_", "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890");
    fs::write(
        repo.path().join("config.txt"),
        format!("token = {fake_token}\n"),
    )
    .expect("write secret file");
    run_git(repo.path(), &["add", "config.txt"]);
    run_git(repo.path(), &["commit", "-m", "feat: add config"]);

    let err = collect_review_snapshot(&ReviewOptions {
        work_dir: Some(repo.path().to_path_buf()),
        base: Some("main".to_string()),
        ..Default::default()
    })
    .await
    .expect_err("secret must be blocked");
    let msg = err.to_string();
    assert!(msg.contains("github-token"), "unexpected error: {msg}");
    assert!(!msg.contains(fake_token), "error leaked secret: {msg}");
}

#[tokio::test]
async fn skills_sync_parses_exact_sync_review_skills_sh_flags_including_empty_strings() {
    let tmp = TempDir::new().expect("create tempdir");
    let skills_root = tmp.path().join("skills");
    write_skill(&skills_root, "docs-and-pr-rules", "Docs rules");
    write_skill(&skills_root, "swift-testing-pro", "Swift testing");
    let overlay_path = tmp.path().join("swift-testing-pro.md");
    fs::write(&overlay_path, "Overlay guidance\n").expect("write overlay");

    let (res1, out1, _err1) = run_cli(
        &[
            "skills",
            "sync",
            "--from",
            skills_root.to_str().expect("utf8 path"),
            "--only",
            "docs-and-pr-rules",
            "--enabled=true",
            "--languages",
            "",
            "--path-pattern",
            "**/*.md,**/*.mdx,.github/**",
            "--lens",
            "codex,standards-simplification,infra-ops",
            "--dry-run",
            "--json",
        ],
        None,
    )
    .await;
    assert!(res1.is_ok(), "sync docs-and-pr-rules failed: {res1:?}");
    let v1: serde_json::Value = serde_json::from_str(&out1).expect("parse dry-run json");
    assert_eq!(v1["dry_run"], true);
    assert_eq!(v1["skills"], serde_json::json!(["docs-and-pr-rules"]));

    let (res2, out2, _err2) = run_cli(
        &[
            "skills",
            "sync",
            "--from",
            skills_root.to_str().expect("utf8 path"),
            "--only",
            "swift-testing-pro",
            "--enabled=true",
            "--project",
            "rapira",
            "--languages",
            "swift",
            "--path-pattern",
            "",
            "--lens",
            "codex,tests-verification",
            "--overlay",
            overlay_path.to_str().expect("utf8 path"),
            "--dry-run",
        ],
        None,
    )
    .await;
    assert!(res2.is_ok(), "sync swift-testing-pro failed: {res2:?}");
    assert!(out2.contains("[dry-run]"), "expected [dry-run] in {out2}");
}

#[tokio::test]
async fn skills_delete_prints_not_found_error_and_exits_nonzero_on_404() {
    let (base_url, recorded) = spawn_mock_server(|req| {
        if req.method == "DELETE" && req.target == "/api/v1/skills/m10-performance" {
            return MockResponse {
                status: "404 Not Found",
                content_type: "application/json",
                body: r#"{"error":{"code":"not_found","message":"review skill \"m10-performance\" not found"}}"#.to_string(),
            };
        }
        MockResponse {
            status: "500 Internal Server Error",
            content_type: "text/plain",
            body: "unexpected request".to_string(),
        }
    })
    .await;

    let (res, _out, _err) = run_cli(
        &["--url", &base_url, "skills", "delete", "m10-performance"],
        None,
    )
    .await;

    let err = res.expect_err("delete 404 must return error");
    assert!(
        err.to_string().to_ascii_lowercase().contains("not found"),
        "expected 'not found' in error: {err}"
    );
    let reqs = recorded.lock().expect("lock recorded");
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].method, "DELETE");
    assert_eq!(reqs[0].target, "/api/v1/skills/m10-performance");
}

struct CwdGuard(std::path::PathBuf);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

#[tokio::test]
async fn review_push_and_watch_sse_and_healthcheck_roundtrip() {
    let (base_url, recorded) = spawn_mock_server(|req| match (req.method.as_str(), req.target.as_str()) {
        ("GET", "/healthz") => MockResponse {
            status: "200 OK",
            content_type: "application/json",
            body: r#"{"status":"ok","database":"ok"}"#.to_string(),
        },
        ("POST", "/api/v1/reviews") => MockResponse {
            status: "201 Created",
            content_type: "application/json",
            body: serde_json::json!({
                "review_id": "rev_123",
                "project": "demo",
                "revision": 1,
                "status": "draft",
                "url": "https://kb.lab.rustatian.me/reviews/rev_123",
                "files": [{
                    "id": 1,
                    "path": "main.rs",
                    "change_type": "added",
                    "added_lines": 1,
                    "deleted_lines": 0,
                    "hunks": []
                }]
            })
            .to_string(),
        },
        ("GET", "/api/v1/reviews/rev_123/events?role=agent") => {
            let sse = concat!(
                "event: initial_state\n",
                "data: {\"review_id\":\"rev_123\",\"review_status\":\"open\",\"current_revision\":1,\"agent_status\":\"listening\",\"watchers\":0}\n\n",
                "event: audit.updated\n",
                "data: {\"event\":\"audit.updated\",\"review_id\":\"rev_123\",\"revision\":1,\"audit_id\":\"aud_1\",\"audit_status\":\"reviewing\"}\n\n",
                "event: agent_review.ready_for_triage\n",
                "data: {\"event\":\"agent_review.ready_for_triage\",\"review_id\":\"rev_123\",\"revision\":1,\"audit_id\":\"aud_1\",\"audit_status\":\"awaiting_triage\"}\n\n"
            );
            MockResponse {
                status: "200 OK",
                content_type: "text/event-stream",
                body: sse.to_string(),
            }
        }
        _ => MockResponse {
            status: "404 Not Found",
            content_type: "application/json",
            body: r#"{"error":{"code":"not_found","message":"route not found"}}"#.to_string(),
        },
    })
    .await;

    let health_url = format!("{base_url}/healthz");
    let (hc_res, _hc_out, _hc_err) = run_cli(&["healthcheck", "--url", &health_url], None).await;
    assert!(hc_res.is_ok(), "healthcheck failed: {hc_res:?}");

    let repo = init_test_repo();
    run_git(repo.path(), &["checkout", "-b", "feat/roundtrip"]);
    fs::write(repo.path().join("main.rs"), "fn main() {}\n").expect("write main.rs");
    run_git(repo.path(), &["add", "main.rs"]);
    run_git(repo.path(), &["commit", "-m", "feat: add main"]);

    let prev_dir = CwdGuard(std::env::current_dir().expect("current dir"));
    std::env::set_current_dir(repo.path()).expect("chdir temp repo");
    let (push_res, push_out, _push_err) = run_cli(
        &[
            "--url",
            &base_url,
            "review",
            "push",
            "--project",
            "demo",
            "--json",
        ],
        None,
    )
    .await;
    drop(prev_dir);

    assert!(push_res.is_ok(), "review push failed: {push_res:?}");
    let push_json: serde_json::Value = serde_json::from_str(&push_out).expect("parse push json");
    assert_eq!(push_json["review_id"], "rev_123");

    let (watch_res, watch_out, _watch_err) = run_cli(
        &[
            "--url",
            &base_url,
            "review",
            "watch",
            "rev_123",
            "--timeout",
            "5s",
        ],
        None,
    )
    .await;
    assert!(watch_res.is_ok(), "review watch failed: {watch_res:?}");
    let watch_json: serde_json::Value = serde_json::from_str(&watch_out).expect("parse watch json");
    assert_eq!(watch_json["event"], "agent_review.ready_for_triage");
    assert_eq!(watch_json["audit_id"], "aud_1");

    let reqs = recorded.lock().expect("lock recorded");
    let push_req = reqs
        .iter()
        .find(|r| r.method == "POST" && r.target == "/api/v1/reviews")
        .expect("expected POST /api/v1/reviews");
    let push_body: serde_json::Value =
        serde_json::from_str(&push_req.body).expect("parse POST /api/v1/reviews body");
    assert_eq!(push_body["project"], "demo");
    assert_eq!(push_body["files"][0]["path"], "main.rs");
    assert_eq!(push_body["files"][0]["after_content"], "fn main() {}\n");
    assert!(
        reqs.iter()
            .any(|r| r.method == "GET" && r.target == "/api/v1/reviews/rev_123/events?role=agent")
    );
}
