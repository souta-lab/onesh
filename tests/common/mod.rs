//! Tiny local HTTP server used by integration tests so no external API calls
//! (and no billing) are required. One request per connection; supports JSON and
//! scripted SSE streams with optional delays.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Debug)]
pub struct MockRequest {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body_bytes: Vec<u8>,
    pub body_text: String,
    pub body_json: Option<Value>,
}

#[derive(Clone, Debug)]
pub enum MockResponse {
    Json {
        status: u16,
        body: Value,
    },
    Text {
        status: u16,
        content_type: String,
        body: String,
    },
    /// Scripted SSE chunks (raw bytes written verbatim). If `events` lacks a
    /// `[DONE]` terminator the server closes the stream abruptly.
    Sse {
        events: Vec<String>,
        delay_ms: u64,
    },
    /// Close the connection without sending a response (transport error).
    Drop,
}

impl MockResponse {
    pub fn ok_json(body: Value) -> Self {
        MockResponse::Json { status: 200, body }
    }
    pub fn status(status: u16, message: &str) -> Self {
        MockResponse::Json {
            status,
            body: serde_json::json!({"error": {"message": message}}),
        }
    }
    pub fn sse(events: Vec<String>) -> Self {
        MockResponse::Sse {
            events,
            delay_ms: 0,
        }
    }
}

pub type Handler = Arc<dyn Fn(usize, &MockRequest) -> MockResponse + Send + Sync + 'static>;

pub struct MockServer {
    pub base_url: String,
    pub requests: Arc<Mutex<Vec<MockRequest>>>,
    pub request_count: Arc<AtomicUsize>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl MockServer {
    pub async fn start<F>(handler: F) -> Self
    where
        F: Fn(usize, &MockRequest) -> MockResponse + Send + Sync + 'static,
    {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let request_count = Arc::new(AtomicUsize::new(0));
        let handler: Handler = Arc::new(handler);
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<std::net::SocketAddr>();
        let reqs = requests.clone();
        let count = request_count.clone();
        let join = std::thread::Builder::new()
            .name("onesh-mock-http".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("mock server runtime");
                rt.block_on(async move {
                    let listener = TcpListener::bind("127.0.0.1:0").await.expect("mock bind");
                    let addr = listener.local_addr().unwrap();
                    let _ = ready_tx.send(addr);
                    let mut shutdown_rx = shutdown_rx;
                    loop {
                        tokio::select! {
                            accepted = listener.accept() => {
                                match accepted {
                                    Ok((stream, _)) => {
                                        let handler = handler.clone();
                                        let reqs = reqs.clone();
                                        let count = count.clone();
                                        tokio::spawn(async move {
                                            serve_connection(stream, handler, reqs, count).await;
                                        });
                                    }
                                    Err(_) => break,
                                }
                            }
                            _ = &mut shutdown_rx => break,
                        }
                    }
                });
            })
            .expect("spawn mock server thread");
        let addr = ready_rx.recv().expect("mock server ready");
        Self {
            base_url: format!("http://{}", addr),
            requests,
            request_count,
            shutdown: Some(shutdown_tx),
            join: Some(join),
        }
    }

    pub fn requests(&self) -> Vec<MockRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn count(&self) -> usize {
        self.request_count.load(Ordering::SeqCst)
    }

    pub async fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = join.join();
            })
            .await;
        }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

async fn serve_connection(
    mut stream: TcpStream,
    handler: Handler,
    requests: Arc<Mutex<Vec<MockRequest>>>,
    count: Arc<AtomicUsize>,
) {
    let mut buf = Vec::<u8>::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        match stream.read(&mut tmp).await {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                    header_end = pos + 4;
                    break;
                }
                if buf.len() > 1024 * 1024 {
                    return;
                }
            }
            Err(_) => return,
        }
    }
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let content_length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        match stream.read(&mut tmp).await {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(_) => return,
        }
    }
    let body_bytes = buf[header_end..(header_end + content_length).min(buf.len())].to_vec();
    let body_text = String::from_utf8_lossy(&body_bytes).into_owned();
    let body_json = serde_json::from_str::<Value>(&body_text).ok();
    let req = MockRequest {
        method,
        path,
        headers,
        body_bytes,
        body_text,
        body_json,
    };
    let index = count.fetch_add(1, Ordering::SeqCst);
    requests.lock().unwrap().push(req.clone());
    let response = handler(index, &req);
    let _ = write_response(&mut stream, response).await;
    let _ = stream.shutdown().await;
}

async fn write_response(stream: &mut TcpStream, response: MockResponse) -> std::io::Result<()> {
    match response {
        MockResponse::Drop => Ok(()),
        MockResponse::Json { status, body } => {
            let bytes = body.to_string();
            let head = format!(
                "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                reason_phrase(status),
                bytes.len()
            );
            stream.write_all(head.as_bytes()).await?;
            stream.write_all(bytes.as_bytes()).await?;
            stream.flush().await
        }
        MockResponse::Text {
            status,
            content_type,
            body,
        } => {
            let head = format!(
                "HTTP/1.1 {status} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                reason_phrase(status),
                content_type,
                body.len()
            );
            stream.write_all(head.as_bytes()).await?;
            stream.write_all(body.as_bytes()).await?;
            stream.flush().await
        }
        MockResponse::Sse { events, delay_ms } => {
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
            stream.write_all(head.as_bytes()).await?;
            for ev in events {
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                stream.write_all(ev.as_bytes()).await?;
                stream.flush().await?;
            }
            Ok(())
        }
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Build an SSE delta event line.
pub fn sse_delta(content: &str) -> String {
    format!(
        "data: {}\n\n",
        serde_json::json!({
            "choices": [{"index": 0, "delta": {"content": content}, "finish_reason": null}]
        })
    )
}

pub fn sse_done() -> String {
    "data: [DONE]\n\n".to_string()
}

/// Build a complete tool-call SSE stream split into argument fragments.
pub fn sse_tool_call_stream(
    id: &str,
    name: &str,
    arguments: &str,
    split_args: bool,
    reasoning: Option<&str>,
    usage: Option<Value>,
) -> Vec<String> {
    let mut events = Vec::new();
    if let Some(r) = reasoning {
        let mid = r.len() / 2;
        let mid = (0..=mid)
            .rev()
            .find(|i| r.is_char_boundary(*i))
            .unwrap_or(0);
        if mid > 0 {
            events.push(format!(
                "data: {}\n\n",
                serde_json::json!({"choices":[{"index":0,"delta":{"reasoning_content":&r[..mid]}}]})
            ));
        }
        if mid < r.len() {
            events.push(format!(
                "data: {}\n\n",
                serde_json::json!({"choices":[{"index":0,"delta":{"reasoning_content":&r[mid..]}}]})
            ));
        }
    }
    // First chunk: id + type + name.
    events.push(format!(
        "data: {}\n\n",
        serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": id,
                        "type": "function",
                        "function": {"name": name, "arguments": ""}
                    }]
                },
                "finish_reason": null
            }]
        })
    ));
    let args: Vec<&str> = if split_args {
        let mid = arguments.len() / 2;
        let mid = (0..=mid)
            .rev()
            .find(|i| arguments.is_char_boundary(*i))
            .unwrap_or(0);
        vec![&arguments[..mid], &arguments[mid..]]
    } else {
        vec![arguments]
    };
    for fragment in args {
        if fragment.is_empty() {
            continue;
        }
        events.push(format!(
            "data: {}\n\n",
            serde_json::json!({
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [{"index": 0, "function": {"arguments": fragment}}]
                    },
                    "finish_reason": null
                }]
            })
        ));
    }
    events.push(format!(
        "data: {}\n\n",
        serde_json::json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
        })
    ));
    if let Some(u) = usage {
        events.push(format!(
            "data: {}\n\n",
            serde_json::json!({"choices": [], "usage": u})
        ));
    }
    events.push(sse_done());
    events
}

/// Build a complete assistant text SSE stream.
pub fn sse_text_stream(text: &str, usage: Option<Value>) -> Vec<String> {
    let mut events = vec![sse_delta(text)];
    events.push(format!(
        "data: {}\n\n",
        serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})
    ));
    if let Some(u) = usage {
        events.push(format!(
            "data: {}\n\n",
            serde_json::json!({"choices": [], "usage": u})
        ));
    }
    events.push(sse_done());
    events
}

// ---------------------------------------------------------------------------
// E2E test fixtures (shared extracted bundle + isolated XDG per test)
// ---------------------------------------------------------------------------

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::LazyLock;

use onesh::paths::XdgPaths;

/// Shared XDG_DATA_HOME with the embedded bundle extracted once per test run.
/// The bundle's external assets are immutable, so tests share it read-only.
pub fn shared_data_home() -> &'static PathBuf {
    static SHARED: LazyLock<PathBuf> = LazyLock::new(|| {
        let root =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-fixtures/shared-data");
        fs::create_dir_all(&root).unwrap();
        let exe = PathBuf::from(env!("CARGO_BIN_EXE_onesh"));
        // Fingerprint the test binary's onesh executable so the shared bundle
        // copy (used for internal CLIs via PATH) is refreshed after rebuilds.
        let md = fs::metadata(&exe).unwrap();
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let fingerprint = format!("{}:{}", md.len(), mtime);
        let lock = onesh::util::FileLock::exclusive(&root.join(".fixture.lock")).unwrap();
        let marker = root.join(".exe-fingerprint");
        let current = fs::read_to_string(&marker).unwrap_or_default();
        let paths = XdgPaths {
            config: root.join("cfg"),
            data: root.join("onesh"),
            state: root.join("state"),
            cache: root.join("cache"),
        };
        if current.trim() != fingerprint {
            let _ = fs::remove_dir_all(paths.data.join("bundles"));
        }
        onesh::bundle::ensure_bundle_with_exe(&paths, Some(&exe))
            .expect("preparing shared bundle fixture");
        if current.trim() != fingerprint {
            fs::write(&marker, &fingerprint).unwrap();
        }
        drop(lock);
        root
    });
    &SHARED
}

pub fn onesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_onesh"))
}

pub struct TestEnv {
    pub tmp: tempfile::TempDir,
    pub root: PathBuf,
    pub workspace: PathBuf,
    pub config_home: PathBuf,
    pub state_home: PathBuf,
    pub cache_home: PathBuf,
    pub home: PathBuf,
    pub paths: XdgPaths,
}

impl TestEnv {
    pub fn new() -> Self {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let workspace = root.join("ws");
        let config_home = root.join("config");
        let state_home = root.join("state");
        let cache_home = root.join("cache");
        let home = root.join("home");
        for d in [&workspace, &config_home, &state_home, &cache_home, &home] {
            fs::create_dir_all(d).unwrap();
        }
        let paths = XdgPaths {
            config: config_home.join("onesh"),
            data: shared_data_home().join("onesh"),
            state: state_home.join("onesh"),
            cache: cache_home.join("onesh"),
        };
        Self {
            tmp,
            root,
            workspace,
            config_home,
            state_home,
            cache_home,
            home,
            paths,
        }
    }

    pub fn write_config(&self, content: &str) {
        let dir = self.config_home.join("onesh");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), content).unwrap();
    }

    pub fn mock_config(&self, base_url: &str, extra: &str) {
        self.mock_config_limit(base_url, 64000, extra);
    }

    pub fn mock_config_limit(&self, base_url: &str, context_limit: usize, extra: &str) {
        let cfg = format!(
            r#"model = "mock/mock-model"

[providers.mock]
base_url = "{base_url}"
api = "openai"
auth = "none"
send_reasoning_content = false
context_limit = 64000

[models]
refresh_hours = 0

[models.overrides."mock/mock-model"]
context_limit = {context_limit}
max_output = 4096
input_cost = 0.15
output_cost = 0.6
cache_read_cost = 0.003

{extra}
"#
        );
        self.write_config(&cfg);
    }

    pub fn base_command(&self) -> Command {
        let mut cmd = Command::new(onesh_bin());
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("XDG_DATA_HOME", shared_data_home())
            .env("XDG_STATE_HOME", &self.state_home)
            .env("XDG_CACHE_HOME", &self.cache_home)
            .env("TERM", "dumb")
            .env("LANG", "C.UTF-8")
            .current_dir(&self.workspace);
        cmd
    }

    pub fn session_files(&self) -> Vec<PathBuf> {
        let root = self.paths.sessions_root();
        let mut out = Vec::new();
        fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            if let Ok(rd) = fs::read_dir(dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        walk(&p, out);
                    } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                        out.push(p);
                    }
                }
            }
        }
        walk(&root, &mut out);
        out.sort();
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    Main,
    Compaction,
    Judge,
}

pub fn classify_request(req: &MockRequest) -> RequestKind {
    let sys = req
        .body_json
        .as_ref()
        .and_then(|b| b.get("messages"))
        .and_then(|m| m.as_array())
        .and_then(|a| a.first())
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("");
    if sys.starts_with("You are compacting") {
        RequestKind::Compaction
    } else if sys.starts_with("You are an independent goal judge") {
        RequestKind::Judge
    } else {
        RequestKind::Main
    }
}

pub fn body_messages(req: &MockRequest) -> Vec<Value> {
    req.body_json
        .as_ref()
        .and_then(|b| b.get("messages"))
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default()
}

pub fn system_prompt(req: &MockRequest) -> String {
    body_messages(req)
        .first()
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string()
}

pub fn user_prompts(req: &MockRequest) -> Vec<String> {
    body_messages(req)
        .into_iter()
        .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
        .filter_map(|m| {
            m.get("content")
                .and_then(|c| c.as_str())
                .map(|s| s.to_string())
        })
        .collect()
}

pub fn last_message(req: &MockRequest) -> Value {
    body_messages(req).last().cloned().unwrap_or(Value::Null)
}

pub fn mock_usage(prompt: u64, completion: u64, hit: Option<u64>, miss: Option<u64>) -> Value {
    let mut v = serde_json::json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": prompt + completion,
    });
    if let Some(h) = hit {
        v["prompt_cache_hit_tokens"] = serde_json::json!(h);
    }
    if let Some(m) = miss {
        v["prompt_cache_miss_tokens"] = serde_json::json!(m);
    }
    v
}

pub fn mock_tool_call_response(
    id: &str,
    command: &str,
    split_args: bool,
    usage: Option<Value>,
) -> MockResponse {
    let args = serde_json::json!({"command": command}).to_string();
    MockResponse::sse(sse_tool_call_stream(
        id, "bash", &args, split_args, None, usage,
    ))
}

pub fn mock_text_response(text: &str, usage: Option<Value>) -> MockResponse {
    MockResponse::sse(sse_text_stream(text, usage))
}

/// Spawned command output helper.
pub fn run(cmd: &mut Command) -> std::process::Output {
    cmd.output().expect("running command")
}

pub fn stdout_str(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub fn stderr_str(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}
