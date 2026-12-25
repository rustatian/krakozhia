#![allow(dead_code)] // Shared across CLI integration test binaries; each binary uses a subset.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use krakozhia::{RunEnv, run};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Default)]
pub struct RecordedRequest {
    pub method: String,
    pub target: String,
    pub body: String,
}

#[derive(Clone)]
pub struct MockResponse {
    pub status: &'static str,
    pub content_type: &'static str,
    pub body: String,
}

impl MockResponse {
    pub fn json(status: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.into(),
        }
    }
}

pub struct CliRunOutput {
    pub result: anyhow::Result<()>,
    pub stdout: String,
    pub stderr: String,
}

pub struct CwdGuard(pub PathBuf);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

pub async fn spawn_mock_server<F>(handler: F) -> (String, Arc<Mutex<Vec<RecordedRequest>>>)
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

pub fn run_git(dir: &Path, args: &[&str]) -> String {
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

pub fn init_repo() -> TempDir {
    let tmp = TempDir::new().expect("create temp repo");
    run_git(tmp.path(), &["init", "-b", "main"]);
    run_git(tmp.path(), &["config", "user.name", "Test User"]);
    run_git(tmp.path(), &["config", "user.email", "test@example.com"]);
    tmp
}

pub async fn run_cli(args: &[&str], config_path: Option<&Path>) -> CliRunOutput {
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
    CliRunOutput {
        result,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    }
}
