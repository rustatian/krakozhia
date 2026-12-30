//! Async JSON-RPC 2.0 client over stdio for one child LSP process.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::process::Child;
use tokio::sync::{Mutex, Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};

use crate::error::LspServiceError;
use crate::process::{ProcessGroupGuard, spawn_in_process_group, terminate_and_wait};

const MAX_LSP_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_LSP_HEADER_LINE_BYTES: usize = 4096;
const MAX_LSP_HEADERS: usize = 32;
const STDIN_CHANNEL_CAPACITY: usize = 64;
const REPLY_CHANNEL_CAPACITY: usize = 64;
const REPLY_SEND_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_RPC_TIMEOUT: Duration = Duration::from_secs(3);
const EXIT_GRACE_TIMEOUT: Duration = Duration::from_millis(500);

type PendingMap = HashMap<i64, oneshot::Sender<Result<Value, String>>>;

struct ProgressState {
    active_tokens: HashSet<String>,
    quiescent: Option<bool>,
    saw_progress: bool,
}

// Rust drops struct fields in declaration order, so pg_guard signals -pgid before child drops.
struct ChildHandle {
    pg_guard: ProcessGroupGuard,
    child: Child,
}

enum WaitAction {
    Ready,
    WaitUntil(Instant),
}

/// Thread-safe handle to a running stdio JSON-RPC 2.0 LSP server.
pub(crate) struct JsonRpcClient {
    writer_tx: mpsc::Sender<Vec<u8>>,
    pending: Arc<Mutex<PendingMap>>,
    progress: Arc<Mutex<ProgressState>>,
    progress_notify: Arc<Notify>,
    alive: Arc<AtomicBool>,
    next_id: AtomicI64,
    shutdown_lock: Mutex<()>,
    child: Mutex<Option<ChildHandle>>,
    writer_task: Mutex<Option<JoinHandle<()>>>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
    stderr_task: Mutex<Option<JoinHandle<()>>>,
}

impl JsonRpcClient {
    /// Spawns `program` with `args` in its own process group and starts stdio tasks.
    pub(crate) fn spawn(
        program: &str,
        args: &[String],
        cwd: &Path,
        envs: &[(String, String)],
    ) -> Result<Self, LspServiceError> {
        let (mut child, pg_guard) = spawn_in_process_group(
            program,
            args,
            cwd,
            envs,
            Stdio::piped(),
            Stdio::piped(),
            Stdio::piped(),
        )
        .map_err(|err| {
            tracing::warn!(program = %program, error = %err, "failed to spawn lsp server");
            LspServiceError::Unavailable("lsp server binary is unavailable".to_string())
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| LspServiceError::Internal("lsp stdin pipe missing".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LspServiceError::Internal("lsp stdout pipe missing".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| LspServiceError::Internal("lsp stderr pipe missing".to_string()))?;

        let (writer_tx, writer_rx) = mpsc::channel(STDIN_CHANNEL_CAPACITY);
        let (reply_tx, reply_rx) = mpsc::channel(REPLY_CHANNEL_CAPACITY);
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let progress = Arc::new(Mutex::new(ProgressState {
            active_tokens: HashSet::new(),
            quiescent: None,
            saw_progress: false,
        }));
        let progress_notify = Arc::new(Notify::new());
        let alive = Arc::new(AtomicBool::new(true));

        let writer_task = tokio::spawn(stdin_writer_loop(
            stdin,
            reply_rx,
            writer_rx,
            Arc::clone(&alive),
            Arc::clone(&pending),
            Arc::clone(&progress_notify),
        ));
        let reader_task = tokio::spawn(stdout_reader_loop(
            stdout,
            reply_tx,
            Arc::clone(&pending),
            Arc::clone(&progress),
            Arc::clone(&progress_notify),
            Arc::clone(&alive),
        ));
        let server_label = program.to_string();
        let stderr_task = tokio::spawn(stderr_drain_loop(stderr, server_label));

        Ok(Self {
            writer_tx,
            pending,
            progress,
            progress_notify,
            alive,
            next_id: AtomicI64::new(1),
            shutdown_lock: Mutex::new(()),
            child: Mutex::new(Some(ChildHandle { pg_guard, child })),
            writer_task: Mutex::new(Some(writer_task)),
            reader_task: Mutex::new(Some(reader_task)),
            stderr_task: Mutex::new(Some(stderr_task)),
        })
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub(crate) async fn is_quiescent(&self, require_server_status: bool) -> bool {
        let state = self.progress.lock().await;
        if !state.active_tokens.is_empty() {
            return false;
        }
        if require_server_status {
            state.quiescent == Some(true)
        } else {
            state.quiescent != Some(false) && (state.quiescent == Some(true) || state.saw_progress)
        }
    }

    /// Sends a JSON-RPC request and waits up to `req_timeout` for send and response.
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
        self.request_unchecked(method, Some(params), req_timeout)
            .await
    }

    async fn request_unchecked(
        &self,
        method: &str,
        params: Option<Value>,
        req_timeout: Duration,
    ) -> Result<Value, LspServiceError> {
        let deadline = Instant::now() + req_timeout;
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

        let mut payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        if let Some(params) = params {
            payload["params"] = params;
        }
        if let Err(err) = self.enqueue_frame_until(&payload, deadline).await {
            self.pending.lock().await.remove(&id);
            return Err(err);
        }

        match timeout_at(deadline, rx).await {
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

    /// Sends a JSON-RPC notification bounded by `send_timeout`.
    pub(crate) async fn notify(
        &self,
        method: &str,
        params: Value,
        send_timeout: Duration,
    ) -> Result<(), LspServiceError> {
        if !self.is_alive() {
            return Err(LspServiceError::Unavailable(
                "lsp server process is not running".to_string(),
            ));
        }
        self.notify_unchecked(method, Some(params), send_timeout)
            .await
    }

    async fn notify_unchecked(
        &self,
        method: &str,
        params: Option<Value>,
        send_timeout: Duration,
    ) -> Result<(), LspServiceError> {
        let mut payload = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        if let Some(params) = params {
            payload["params"] = params;
        }
        self.enqueue_frame_until(&payload, Instant::now() + send_timeout)
            .await
    }

    async fn enqueue_frame_until(
        &self,
        payload: &Value,
        deadline: Instant,
    ) -> Result<(), LspServiceError> {
        let frame = encode_jsonrpc_frame(payload)?;
        match timeout_at(deadline, self.writer_tx.send(frame)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(LspServiceError::Unavailable(
                "lsp stdin writer closed".to_string(),
            )),
            Err(_) => Err(LspServiceError::Timeout(
                "lsp stdin write timed out".to_string(),
            )),
        }
    }

    /// Waits for initial indexing to finish, returning `true` if quiescent or `false` on timeout.
    pub(crate) async fn wait_quiescent(
        &self,
        wait_timeout: Duration,
        require_server_status: bool,
    ) -> bool {
        let start = Instant::now();
        let deadline = start + wait_timeout;
        let settle_until = (start + Duration::from_millis(500)).min(deadline);

        loop {
            // Register the waiter before inspecting alive/progress so no notify_waiters() is lost.
            let notified = self.progress_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if !self.is_alive() {
                return false;
            }
            let action = {
                let state = self.progress.lock().await;
                match (
                    state.quiescent,
                    state.active_tokens.is_empty(),
                    require_server_status,
                    state.saw_progress,
                ) {
                    (Some(true), true, _, _) => WaitAction::Ready,
                    (Some(false), _, _, _) | (_, false, _, _) | (None, true, true, _) => {
                        WaitAction::WaitUntil(deadline)
                    }
                    (None, true, false, true) => WaitAction::Ready,
                    (None, true, false, false) => {
                        if Instant::now() >= settle_until {
                            WaitAction::Ready
                        } else {
                            WaitAction::WaitUntil(settle_until)
                        }
                    }
                }
            };
            let sleep_until = match action {
                WaitAction::Ready => return true,
                WaitAction::WaitUntil(target) => target,
            };
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let _ = timeout(sleep_until.saturating_duration_since(now), notified).await;
        }
    }

    /// Sends bounded LSP `shutdown` and `exit`, then terminates and reaps the child process group.
    pub(crate) async fn shutdown(&self) {
        let _shutdown_guard = self.shutdown_lock.lock().await;
        let was_alive = self.alive.swap(false, Ordering::AcqRel);
        if was_alive {
            // Omit params so strict LSP 3.17 servers such as TypeScript 7 accept shutdown and exit.
            let _ = self
                .request_unchecked("shutdown", None, SHUTDOWN_RPC_TIMEOUT)
                .await;
            let _ = self
                .notify_unchecked("exit", None, SHUTDOWN_RPC_TIMEOUT)
                .await;
        }
        fail_all_pending(&self.pending, "lsp server shutting down").await;
        self.progress_notify.notify_waiters();

        if let Some(mut handle) = self.child.lock().await.take() {
            if was_alive
                && matches!(
                    timeout(EXIT_GRACE_TIMEOUT, handle.child.wait()).await,
                    Ok(Ok(_))
                )
            {
                handle.pg_guard.disarm();
            } else {
                if let Some(task) = self.writer_task.lock().await.take() {
                    task.abort();
                }
                terminate_and_wait(&mut handle.child, &mut handle.pg_guard).await;
            }
        }
        if let Some(task) = self.writer_task.lock().await.take() {
            task.abort();
        }
        if let Some(task) = self.reader_task.lock().await.take() {
            task.abort();
        }
        if let Some(task) = self.stderr_task.lock().await.take() {
            task.abort();
        }
    }
}

fn encode_jsonrpc_frame(payload: &Value) -> Result<Vec<u8>, LspServiceError> {
    let encoded = serde_json::to_vec(payload)
        .map_err(|err| LspServiceError::Internal(format!("jsonrpc encode failed: {err}")))?;
    let header = format!("Content-Length: {}\r\n\r\n", encoded.len());
    let mut frame = Vec::with_capacity(header.len() + encoded.len());
    frame.extend_from_slice(header.as_bytes());
    frame.extend_from_slice(&encoded);
    Ok(frame)
}

async fn stdin_writer_loop<W: AsyncWrite + Unpin>(
    mut stdin: W,
    mut reply_rx: mpsc::Receiver<Vec<u8>>,
    mut writer_rx: mpsc::Receiver<Vec<u8>>,
    alive: Arc<AtomicBool>,
    pending: Arc<Mutex<PendingMap>>,
    progress_notify: Arc<Notify>,
) {
    let mut reply_open = true;
    let mut writer_open = true;
    while reply_open || writer_open {
        let frame = tokio::select! {
            biased;
            msg = reply_rx.recv(), if reply_open => match msg {
                Some(frame) => frame,
                None => {
                    reply_open = false;
                    continue;
                }
            },
            msg = writer_rx.recv(), if writer_open => match msg {
                Some(frame) => frame,
                None => {
                    writer_open = false;
                    continue;
                }
            },
        };
        if stdin.write_all(&frame).await.is_err() || stdin.flush().await.is_err() {
            break;
        }
    }
    alive.store(false, Ordering::Release);
    fail_all_pending(&pending, "lsp stdin closed").await;
    progress_notify.notify_waiters();
}

async fn stdout_reader_loop(
    stdout: tokio::process::ChildStdout,
    reply_tx: mpsc::Sender<Vec<u8>>,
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
        if dispatch_message(
            msg,
            &reply_tx,
            REPLY_SEND_TIMEOUT,
            &pending,
            &progress,
            &progress_notify,
        )
        .await
        .is_err()
        {
            tracing::warn!("lsp reply queue full or closed; closing stalled session");
            break;
        }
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
    writer_tx: &mpsc::Sender<Vec<u8>>,
    reply_send_timeout: Duration,
    pending: &Arc<Mutex<PendingMap>>,
    progress: &Arc<Mutex<ProgressState>>,
    progress_notify: &Arc<Notify>,
) -> Result<(), ()> {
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
            let frame = encode_jsonrpc_frame(&reply).map_err(|_| ())?;
            match timeout(reply_send_timeout, writer_tx.send(frame)).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) | Err(_) => return Err(()),
            }
        }
        (None, Some(id)) => {
            let Some(req_id) = id.as_i64() else {
                return Ok(());
            };
            let tx = pending.lock().await.remove(&req_id);
            let Some(tx) = tx else {
                return Ok(());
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
    Ok(())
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

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[tokio::test]
    async fn dispatch_message_waits_for_transient_burst_and_fails_on_stalled_queue() {
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(b"occupied".to_vec()).await.unwrap();
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let progress = Arc::new(Mutex::new(ProgressState {
            active_tokens: HashSet::new(),
            quiescent: None,
            saw_progress: false,
        }));
        let notify = Arc::new(Notify::new());
        let req = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "workspace/configuration",
            "params": { "items": [{}] }
        });

        // Stalled queue times out and signals session close.
        assert!(
            dispatch_message(
                req.clone(),
                &tx,
                Duration::from_millis(30),
                &pending,
                &progress,
                &notify,
            )
            .await
            .is_err()
        );

        // Transient full queue succeeds once stdin_writer_loop drains a slot.
        let pop_task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let first = rx.recv().await.unwrap();
            assert_eq!(first, b"occupied");
            rx.recv().await.unwrap()
        });
        assert!(
            dispatch_message(
                req,
                &tx,
                Duration::from_millis(500),
                &pending,
                &progress,
                &notify,
            )
            .await
            .is_ok()
        );
        let reply = String::from_utf8(pop_task.await.unwrap()).unwrap();
        assert!(reply.contains("\"id\":42"));
        assert!(reply.contains("[null]"));
    }

    #[tokio::test]
    async fn stdin_write_timeout_returns_timeout_and_cleans_pending() {
        let tmp = TempDir::new().unwrap();
        let client = JsonRpcClient::spawn(
            "sh",
            &["-c".to_string(), "sleep 30".to_string()],
            tmp.path(),
            &[],
        )
        .unwrap();
        let payload = json!({ "blob": "x".repeat(32 * 1024) });
        let mut filled = false;
        for _ in 0..200 {
            if matches!(
                client
                    .notify("custom/pad", payload.clone(), Duration::from_millis(20))
                    .await,
                Err(LspServiceError::Timeout(_))
            ) {
                filled = true;
                break;
            }
        }
        assert!(filled, "expected stalled child stdin to fill writer queue");

        let res = client
            .request("textDocument/hover", payload, Duration::from_millis(30))
            .await;
        match res {
            Err(LspServiceError::Timeout(msg)) => {
                assert!(
                    msg.contains("stdin write timed out"),
                    "expected stdin write timeout, got: {msg}"
                );
            }
            other => panic!("expected stdin write timeout, got: {other:?}"),
        }
        assert!(client.pending.lock().await.is_empty());

        client.alive.store(false, Ordering::Release);
        client.shutdown().await;
    }

    #[tokio::test]
    async fn stdin_writer_loop_prioritizes_server_replies_over_client_queue() {
        let (writer, mut reader) = tokio::io::duplex(4096);
        let (reply_tx, reply_rx) = mpsc::channel(4);
        let (writer_tx, writer_rx) = mpsc::channel(4);
        writer_tx.send(b"CLIENT".to_vec()).await.unwrap();
        reply_tx.send(b"REPLY".to_vec()).await.unwrap();
        drop(reply_tx);
        drop(writer_tx);

        let alive = Arc::new(AtomicBool::new(true));
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let notify = Arc::new(Notify::new());
        let task = tokio::spawn(stdin_writer_loop(
            writer,
            reply_rx,
            writer_rx,
            Arc::clone(&alive),
            pending,
            notify,
        ));
        let mut captured = Vec::new();
        reader.read_to_end(&mut captured).await.unwrap();
        task.await.unwrap();
        assert_eq!(captured, b"REPLYCLIENT");
        assert!(!alive.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn server_request_replies_succeed_while_client_queue_is_full() {
        let tmp = TempDir::new().unwrap();
        let go_file = tmp.path().join("go");
        let drain_file = tmp.path().join("drain");
        let reply_log_file = tmp.path().join("reply.json");
        let py_path = tmp.path().join("stall_stdin_emit_reply.py");
        std::fs::write(
            &py_path,
            r#"import json, os, sys, time
go_file, drain_file, reply_log_file = sys.argv[1], sys.argv[2], sys.argv[3]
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
while not os.path.exists(go_file):
    time.sleep(0.01)
send({"jsonrpc": "2.0", "id": 77, "method": "workspace/configuration", "params": {"items": [{}]}})
send({"jsonrpc": "2.0", "method": "experimental/serverStatus", "params": {"quiescent": True}})
while not os.path.exists(drain_file):
    time.sleep(0.01)
pad_count = 0
while True:
    msg = read_msg()
    if msg is None:
        break
    if msg.get("method") == "custom/pad":
        pad_count += 1
    elif msg.get("id") == 77:
        tmp_path = reply_log_file + ".tmp"
        with open(tmp_path, "w", encoding="utf-8") as fh:
            json.dump({"id": msg["id"], "result": msg.get("result"), "pads_before_reply": pad_count}, fh)
        os.replace(tmp_path, reply_log_file)
        break
"#,
        )
        .unwrap();

        let client = JsonRpcClient::spawn(
            "python3",
            &[
                py_path.to_string_lossy().into_owned(),
                go_file.to_string_lossy().into_owned(),
                drain_file.to_string_lossy().into_owned(),
                reply_log_file.to_string_lossy().into_owned(),
            ],
            tmp.path(),
            &[],
        )
        .unwrap();
        let payload = json!({ "blob": "x".repeat(32 * 1024) });
        let mut sent_pads = 0usize;
        let mut filled = false;
        for _ in 0..200 {
            if matches!(
                client
                    .notify("custom/pad", payload.clone(), Duration::from_millis(20))
                    .await,
                Err(LspServiceError::Timeout(_))
            ) {
                filled = true;
                break;
            }
            sent_pads += 1;
        }
        assert!(filled, "expected stalled child stdin to fill writer queue");
        assert!(sent_pads > 0);

        std::fs::write(&go_file, b"go").unwrap();
        assert!(client.wait_quiescent(Duration::from_secs(2), true).await);
        assert!(client.is_quiescent(true).await);
        assert!(client.is_alive());

        std::fs::write(&drain_file, b"drain").unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !reply_log_file.is_file() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let reply: Value =
            serde_json::from_str(&std::fs::read_to_string(&reply_log_file).unwrap()).unwrap();
        assert_eq!(reply["id"], 77);
        assert_eq!(reply["result"], json!([null]));
        assert!(
            reply["pads_before_reply"].as_u64().unwrap() < sent_pads as u64,
            "expected reply id 77 before all {sent_pads} pad frames, got: {reply}"
        );

        client.alive.store(false, Ordering::Release);
        client.shutdown().await;
    }

    #[tokio::test]
    async fn progress_notifications_mark_non_rust_quiescent_and_wake_waiter() {
        let tmp = TempDir::new().unwrap();
        let client = JsonRpcClient::spawn(
            "sh",
            &["-c".to_string(), "sleep 30".to_string()],
            tmp.path(),
            &[],
        )
        .unwrap();
        let begin = json!({ "token": "idx", "value": { "kind": "begin" } });
        let end = json!({ "token": "idx", "value": { "kind": "end" } });

        handle_notification(
            "$/progress",
            Some(&begin),
            &client.progress,
            &client.progress_notify,
        )
        .await;
        assert!(!client.is_quiescent(false).await);
        assert!(!client.is_quiescent(true).await);

        let progress_end = Arc::clone(&client.progress);
        let notify_end = Arc::clone(&client.progress_notify);
        let wake = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            handle_notification("$/progress", Some(&end), &progress_end, &notify_end).await;
        });
        assert!(client.wait_quiescent(Duration::from_secs(1), false).await);
        wake.await.unwrap();
        assert!(client.is_quiescent(false).await);
        assert!(!client.is_quiescent(true).await);

        handle_notification(
            "experimental/serverStatus",
            Some(&json!({ "quiescent": true })),
            &client.progress,
            &client.progress_notify,
        )
        .await;
        assert!(client.is_quiescent(true).await);

        client.alive.store(false, Ordering::Release);
        client.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_and_exit_omit_params_key() {
        let tmp = TempDir::new().unwrap();
        let report_file = tmp.path().join("shutdown-report.json");
        let py_path = tmp.path().join("strict_shutdown.py");
        std::fs::write(
            &py_path,
            r#"import json, sys
report_file = sys.argv[1]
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
shutdown_had_params = None
exit_had_params = None
while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    if method == "shutdown":
        shutdown_had_params = "params" in msg
        if shutdown_had_params:
            send({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32602, "message": "InvalidParams"}})
        else:
            send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    elif method == "exit":
        exit_had_params = "params" in msg
        with open(report_file, "w", encoding="utf-8") as fh:
            json.dump({"shutdown_had_params": shutdown_had_params, "exit_had_params": exit_had_params}, fh)
        sys.exit(0 if (shutdown_had_params is False and exit_had_params is False) else 1)
"#,
        )
        .unwrap();

        let client = JsonRpcClient::spawn(
            "python3",
            &[
                py_path.to_string_lossy().into_owned(),
                report_file.to_string_lossy().into_owned(),
            ],
            tmp.path(),
            &[],
        )
        .unwrap();
        client.shutdown().await;

        let report: Value =
            serde_json::from_str(&std::fs::read_to_string(&report_file).unwrap()).unwrap();
        assert_eq!(report["shutdown_had_params"], json!(false));
        assert_eq!(report["exit_had_params"], json!(false));
    }
}
