//! Async JSON-RPC 2.0 client over stdio for one child LSP process.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, Notify, oneshot};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::error::LspServiceError;
use crate::process::{ProcessGroupGuard, terminate_and_wait};

const MAX_LSP_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_LSP_HEADER_LINE_BYTES: usize = 4096;
const MAX_LSP_HEADERS: usize = 32;
const SHUTDOWN_RPC_TIMEOUT: Duration = Duration::from_secs(3);
const EXIT_GRACE_TIMEOUT: Duration = Duration::from_millis(500);

type PendingMap = HashMap<i64, oneshot::Sender<Result<Value, String>>>;

struct ProgressState {
    active_tokens: HashSet<String>,
    quiescent: Option<bool>,
    saw_progress: bool,
}

struct ChildHandle {
    child: Child,
    pg_guard: ProcessGroupGuard,
}

/// Thread-safe handle to a running stdio JSON-RPC 2.0 LSP server.
pub(crate) struct JsonRpcClient {
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<PendingMap>>,
    progress: Arc<Mutex<ProgressState>>,
    progress_notify: Arc<Notify>,
    alive: Arc<AtomicBool>,
    next_id: AtomicI64,
    shutdown_lock: Mutex<()>,
    child: Mutex<Option<ChildHandle>>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
    stderr_task: Mutex<Option<JoinHandle<()>>>,
}

impl JsonRpcClient {
    /// Spawns `program` with `args` in its own process group and starts stdio reader tasks.
    pub(crate) fn spawn(
        program: &str,
        args: &[String],
        cwd: &Path,
        envs: &[(String, String)],
    ) -> Result<Self, LspServiceError> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (key, value) in envs {
            cmd.env(key, value);
        }
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd.spawn().map_err(|err| {
            tracing::warn!(program = %program, error = %err, "failed to spawn lsp server");
            LspServiceError::Unavailable("lsp server binary is unavailable".to_string())
        })?;
        let pg_guard = ProcessGroupGuard::new(child.id());

        let stdin = Arc::new(Mutex::new(child.stdin.take().ok_or_else(|| {
            LspServiceError::Internal("lsp stdin pipe missing".to_string())
        })?));
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LspServiceError::Internal("lsp stdout pipe missing".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| LspServiceError::Internal("lsp stderr pipe missing".to_string()))?;

        let pending = Arc::new(Mutex::new(HashMap::new()));
        let progress = Arc::new(Mutex::new(ProgressState {
            active_tokens: HashSet::new(),
            quiescent: None,
            saw_progress: false,
        }));
        let progress_notify = Arc::new(Notify::new());
        let alive = Arc::new(AtomicBool::new(true));

        let reader_task = tokio::spawn(stdout_reader_loop(
            stdout,
            Arc::clone(&stdin),
            Arc::clone(&pending),
            Arc::clone(&progress),
            Arc::clone(&progress_notify),
            Arc::clone(&alive),
        ));
        let server_label = program.to_string();
        let stderr_task = tokio::spawn(stderr_drain_loop(stderr, server_label));

        Ok(Self {
            stdin,
            pending,
            progress,
            progress_notify,
            alive,
            next_id: AtomicI64::new(1),
            shutdown_lock: Mutex::new(()),
            child: Mutex::new(Some(ChildHandle { child, pg_guard })),
            reader_task: Mutex::new(Some(reader_task)),
            stderr_task: Mutex::new(Some(stderr_task)),
        })
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub(crate) async fn is_quiescent(&self) -> bool {
        let state = self.progress.lock().await;
        state.quiescent == Some(true) && state.active_tokens.is_empty()
    }

    /// Sends a JSON-RPC request and waits up to `req_timeout` for its response.
    pub(crate) async fn request(
        &self,
        method: &str,
        params: Value,
        req_timeout: Duration,
    ) -> Result<Value, LspServiceError> {
        if !self.is_alive() {
            return Err(LspServiceError::Unavailable(
                "lsp server process is not running".to_string(),
            ));
        }
        self.request_unchecked(method, params, req_timeout).await
    }

    async fn request_unchecked(
        &self,
        method: &str,
        params: Value,
        req_timeout: Duration,
    ) -> Result<Value, LspServiceError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().await;
            pending.insert(id, tx);
            if !self.is_alive() && method != "shutdown" {
                pending.remove(&id);
                return Err(LspServiceError::Unavailable(
                    "lsp server process is not running".to_string(),
                ));
            }
        }

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = write_jsonrpc_frame(&self.stdin, &payload).await {
            self.pending.lock().await.remove(&id);
            return Err(err);
        }

        match timeout(req_timeout, rx).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(rpc_err))) => Err(LspServiceError::Internal(format!(
                "lsp request {method} failed: {rpc_err}"
            ))),
            Ok(Err(_)) => Err(LspServiceError::Unavailable(format!(
                "lsp server closed while handling {method}"
            ))),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(LspServiceError::Timeout(format!(
                    "lsp request {method} timed out"
                )))
            }
        }
    }

    /// Sends a JSON-RPC notification without waiting for a response.
    pub(crate) async fn notify(&self, method: &str, params: Value) -> Result<(), LspServiceError> {
        if !self.is_alive() {
            return Err(LspServiceError::Unavailable(
                "lsp server process is not running".to_string(),
            ));
        }
        self.notify_unchecked(method, params).await
    }

    async fn notify_unchecked(&self, method: &str, params: Value) -> Result<(), LspServiceError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        write_jsonrpc_frame(&self.stdin, &payload).await
    }

    /// Waits for initial indexing to finish, returning `true` if quiescent or `false` on timeout.
    pub(crate) async fn wait_quiescent(
        &self,
        wait_timeout: Duration,
        require_server_status: bool,
    ) -> bool {
        let start = tokio::time::Instant::now();
        let deadline = start + wait_timeout;
        let settle_until = (start + Duration::from_millis(500)).min(deadline);

        loop {
            if !self.is_alive() {
                return false;
            }
            let (ready, waiting_status) = {
                let state = self.progress.lock().await;
                if state.quiescent == Some(true) && state.active_tokens.is_empty() {
                    (true, false)
                } else if state.quiescent == Some(false)
                    || !state.active_tokens.is_empty()
                    || require_server_status
                {
                    (false, true)
                } else if state.saw_progress {
                    (true, false)
                } else {
                    (tokio::time::Instant::now() >= settle_until, false)
                }
            };
            if ready {
                return true;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let sleep_until = if waiting_status {
                deadline
            } else {
                settle_until
            };
            let remaining = sleep_until.saturating_duration_since(now);
            let _ = timeout(remaining, self.progress_notify.notified()).await;
        }
    }

    /// Sends LSP `shutdown` and `exit`, then terminates and reaps the child process group.
    pub(crate) async fn shutdown(&self) {
        let _shutdown_guard = self.shutdown_lock.lock().await;
        let was_alive = self.alive.swap(false, Ordering::AcqRel);
        if was_alive {
            let _ = self
                .request_unchecked("shutdown", Value::Null, SHUTDOWN_RPC_TIMEOUT)
                .await;
            let _ = self.notify_unchecked("exit", Value::Null).await;
        }
        fail_all_pending(&self.pending, "lsp server shutting down").await;
        self.progress_notify.notify_waiters();

        if let Some(mut handle) = self.child.lock().await.take() {
            if matches!(
                timeout(EXIT_GRACE_TIMEOUT, handle.child.wait()).await,
                Ok(Ok(_))
            ) {
                handle.pg_guard.disarm();
            } else {
                terminate_and_wait(&mut handle.child, &mut handle.pg_guard).await;
            }
        }
        if let Some(task) = self.reader_task.lock().await.take() {
            task.abort();
        }
        if let Some(task) = self.stderr_task.lock().await.take() {
            task.abort();
        }
    }
}

async fn write_jsonrpc_frame(
    stdin: &Arc<Mutex<ChildStdin>>,
    payload: &Value,
) -> Result<(), LspServiceError> {
    let encoded = serde_json::to_vec(payload)
        .map_err(|err| LspServiceError::Internal(format!("jsonrpc encode failed: {err}")))?;
    let header = format!("Content-Length: {}\r\n\r\n", encoded.len());
    let mut writer = stdin.lock().await;
    writer
        .write_all(header.as_bytes())
        .await
        .map_err(|err| LspServiceError::Unavailable(format!("lsp write failed: {err}")))?;
    writer
        .write_all(&encoded)
        .await
        .map_err(|err| LspServiceError::Unavailable(format!("lsp write failed: {err}")))?;
    writer
        .flush()
        .await
        .map_err(|err| LspServiceError::Unavailable(format!("lsp flush failed: {err}")))?;
    Ok(())
}

async fn stdout_reader_loop(
    stdout: tokio::process::ChildStdout,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<PendingMap>>,
    progress: Arc<Mutex<ProgressState>>,
    progress_notify: Arc<Notify>,
    alive: Arc<AtomicBool>,
) {
    let mut reader = BufReader::new(stdout);
    loop {
        let Some(content_len) = read_content_length(&mut reader).await else {
            break;
        };
        if content_len > MAX_LSP_MESSAGE_BYTES {
            tracing::warn!(content_len, "lsp message exceeded cap; closing session");
            break;
        }
        let mut body = vec![0u8; content_len];
        if reader.read_exact(&mut body).await.is_err() {
            break;
        }
        let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
            tracing::debug!("ignoring malformed jsonrpc frame from lsp server");
            continue;
        };
        dispatch_message(msg, &stdin, &pending, &progress, &progress_notify).await;
    }

    alive.store(false, Ordering::Release);
    fail_all_pending(&pending, "lsp stdout closed").await;
    progress_notify.notify_waiters();
}

async fn read_content_length<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Option<usize> {
    let mut content_len = None;
    let mut buf = Vec::new();
    for _ in 0..MAX_LSP_HEADERS {
        buf.clear();
        let read = (&mut *reader)
            .take(MAX_LSP_HEADER_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut buf)
            .await
            .ok()?;
        if read == 0 || buf.len() > MAX_LSP_HEADER_LINE_BYTES {
            return None;
        }
        let line = std::str::from_utf8(&buf).ok()?;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return content_len;
        }
        if let Some((name, value)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = value.trim().parse::<usize>().ok();
        }
    }
    None
}

async fn dispatch_message(
    msg: Value,
    stdin: &Arc<Mutex<ChildStdin>>,
    pending: &Arc<Mutex<PendingMap>>,
    progress: &Arc<Mutex<ProgressState>>,
    progress_notify: &Arc<Notify>,
) {
    let method = msg.get("method").and_then(Value::as_str);
    let id = msg.get("id");

    match (method, id) {
        (Some(method), Some(id)) => {
            let result = server_request_reply(method, msg.get("params"));
            let reply = json!({
                "jsonrpc": "2.0",
                "id": id.clone(),
                "result": result,
            });
            // Write server->client replies off the stdout reader task so a full stdin pipe cannot deadlock.
            let stdin = Arc::clone(stdin);
            tokio::spawn(async move {
                let _ = write_jsonrpc_frame(&stdin, &reply).await;
            });
        }
        (None, Some(id)) => {
            let Some(req_id) = id.as_i64() else {
                return;
            };
            let tx = pending.lock().await.remove(&req_id);
            let Some(tx) = tx else {
                return;
            };
            let outcome = if let Some(err) = msg.get("error") {
                Err(err.to_string())
            } else {
                Ok(msg.get("result").cloned().unwrap_or(Value::Null))
            };
            let _ = tx.send(outcome);
        }
        (Some(method), None) => {
            handle_notification(method, msg.get("params"), progress, progress_notify).await;
        }
        (None, None) => {}
    }
}

fn server_request_reply(method: &str, params: Option<&Value>) -> Value {
    match method {
        "workspace/configuration" => {
            let count = params
                .and_then(|p| p.get("items"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            Value::Array(vec![Value::Null; count])
        }
        "workspace/applyEdit" => json!({
            "applied": false,
            "failureReason": "read-only"
        }),
        _ => Value::Null,
    }
}

async fn handle_notification(
    method: &str,
    params: Option<&Value>,
    progress: &Arc<Mutex<ProgressState>>,
    progress_notify: &Arc<Notify>,
) {
    let Some(params) = params else {
        return;
    };
    match method {
        "$/progress" => {
            let Some(token) = params.get("token").map(token_key) else {
                return;
            };
            let kind = params
                .get("value")
                .and_then(|v| v.get("kind"))
                .and_then(Value::as_str);
            let mut state = progress.lock().await;
            match kind {
                Some("begin") => {
                    state.saw_progress = true;
                    state.active_tokens.insert(token);
                }
                Some("end") => {
                    state.saw_progress = true;
                    state.active_tokens.remove(&token);
                }
                _ => {}
            }
            drop(state);
            progress_notify.notify_waiters();
        }
        "experimental/serverStatus" => {
            if let Some(quiescent) = params.get("quiescent").and_then(Value::as_bool) {
                let mut state = progress.lock().await;
                state.quiescent = Some(quiescent);
                drop(state);
                progress_notify.notify_waiters();
            }
        }
        _ => {}
    }
}

fn token_key(token: &Value) -> String {
    match token {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

async fn fail_all_pending(pending: &Arc<Mutex<PendingMap>>, reason: &str) {
    let drained: Vec<_> = pending.lock().await.drain().collect();
    for (_id, tx) in drained {
        let _ = tx.send(Err(reason.to_string()));
    }
}

async fn stderr_drain_loop(mut stderr: tokio::process::ChildStderr, server_label: String) {
    let mut buf = [0u8; 4096];
    while let Ok(n) = stderr.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&buf[..n]);
        let line = krakozhia_protocol::sanitize_inline(text.trim(), Some(300));
        if !line.is_empty() {
            tracing::debug!(server = %server_label, output = %line, "lsp stderr");
        }
    }
}
