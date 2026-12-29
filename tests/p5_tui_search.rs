//! P5 interactive TUI (tmux/PTY) and search CLI tests.

mod common;

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};

type SearchRequestLog = Arc<Mutex<Vec<(String, String, String, Value)>>>;

// ---------------------------------------------------------------------------
// search
// ---------------------------------------------------------------------------

#[test]
fn search_unset_and_missing_key_return_reasons_without_tools_change() {
    let env = TestEnv::new();
    env.write_config(
        r#"model = "mock/mock-model"
[providers.mock]
base_url = "http://127.0.0.1:1"
api = "openai"
auth = "none"
context_limit = 64000
[models]
refresh_hours = 0
"#,
    );
    let mut cmd = env.base_command();
    cmd.args(["search", "rust borrow checker"]);
    let out = run(&mut cmd);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr_str(&out).contains("search is not configured"),
        "{}",
        stderr_str(&out)
    );
    assert!(stdout_str(&out).is_empty());

    // Configured provider but missing API key env.
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(|_, _| MockResponse::ok_json(json!({"results": []}))).await
    });
    env.mock_config(
        &server.base_url,
        &format!(
            "[search]\nprovider = \"tavily\"\nbase_url = \"{}/search\"\napi_key_env = \"ONESHTEST_SEARCH_KEY\"\n",
            server.base_url
        ),
    );
    let mut cmd = env.base_command();
    cmd.args(["search", "query"]);
    let out = run(&mut cmd);
    assert_eq!(out.status.code(), Some(2));
    let err = stderr_str(&out);
    assert!(err.contains("ONESHTEST_SEARCH_KEY"), "{err}");
    assert!(err.contains("not configured"), "{err}");
    assert_eq!(server.count(), 0, "no HTTP call without credentials");
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn search_help_prints_usage_without_config() {
    let env = TestEnv::new();
    let mut cmd = env.base_command();
    cmd.args(["search", "--help"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    let stdout = stdout_str(&out);
    assert!(stdout.contains("Usage: search <query...>"), "{stdout}");
    assert!(
        stdout.contains("Supported providers: tavily, brave."),
        "{stdout}"
    );
    assert!(!stdout.contains("not configured"), "{stdout}");
}

#[test]
fn search_tavily_mock_sends_configured_request_and_renders_results() {
    let env = TestEnv::new();
    let reqs: SearchRequestLog = Arc::new(Mutex::new(Vec::new()));
    let rh = reqs.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_, req| {
            let auth = req
                .headers
                .get("authorization")
                .cloned()
                .unwrap_or_default();
            let body = req.body_json.clone().unwrap_or(Value::Null);
            rh.lock()
                .unwrap()
                .push((req.method.clone(), req.path.clone(), auth, body));
            MockResponse::ok_json(json!({
                "results": [
                    {"title": "Result One", "url": "https://example.com/1", "content": "first snippet"},
                    {"title": "Result Two", "url": "https://example.com/2", "content": "second snippet"},
                    {"title": "Result Three", "url": "https://example.com/3", "content": "third snippet"}
                ]
            }))
        })
        .await
    });
    env.mock_config(
        &server.base_url,
        &format!(
            "[search]\nprovider = \"tavily\"\nbase_url = \"{}/search\"\napi_key_env = \"ONESHTEST_SEARCH_KEY\"\nmax_results = 2\n",
            server.base_url
        ),
    );
    let mut cmd = env.base_command();
    cmd.env("ONESHTEST_SEARCH_KEY", "unit-test-secret-value");
    cmd.args(["search", "hello", "world"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    let stdout = stdout_str(&out);
    assert!(stdout.contains("1. Result One"), "{stdout}");
    assert!(stdout.contains("https://example.com/1"), "{stdout}");
    assert!(stdout.contains("first snippet"), "{stdout}");
    assert!(stdout.contains("2. Result Two"), "{stdout}");
    assert!(
        !stdout.contains("Result Three"),
        "max_results=2 limits output: {stdout}"
    );
    let captured = reqs.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].0, "POST");
    assert_eq!(captured[0].1, "/search");
    assert!(
        captured[0].2.starts_with("Bearer "),
        "auth header forwarded"
    );
    assert_eq!(captured[0].3["query"], "hello world");
    assert_eq!(captured[0].3["max_results"], 2);
    assert!(!stdout.contains("unit-test-secret-value"));
    assert!(!stderr_str(&out).contains("unit-test-secret-value"));
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn search_brave_mock_and_main_tool_definition_unchanged() {
    let env = TestEnv::new();
    let seen_auth = Arc::new(Mutex::new(false));
    let sa = seen_auth.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_, req| {
            if req.path.starts_with("/search?") {
                if req
                    .headers
                    .get("x-subscription-token")
                    .map(|v| v.starts_with("unit-"))
                    .unwrap_or(false)
                {
                    *sa.lock().unwrap() = true;
                }
                MockResponse::ok_json(json!({
                    "web": {"results": [
                        {"title": "Brave Hit", "url": "https://brave.example/x", "description": "brave snippet"}
                    ]}
                }))
            } else {
                // Main chat request: must keep exactly the fixed system prompt
                // and the single bash tool even with [search] configured.
                let body = req.body_json.clone().unwrap();
                let tools = body["tools"].as_array().unwrap();
                assert_eq!(tools.len(), 1);
                assert_eq!(tools[0]["function"]["name"], "bash");
                assert_eq!(
                    body["messages"][0]["content"].as_str().unwrap(),
                    onesh::prompt::SYSTEM_PROMPT
                );
                mock_text_response("main answer", None)
            }
        })
        .await
    });
    env.mock_config(
        &server.base_url,
        &format!(
            "[search]\nprovider = \"brave\"\nbase_url = \"{}/search\"\napi_key_env = \"ONESHTEST_BRAVE_KEY\"\n",
            server.base_url
        ),
    );
    let mut cmd = env.base_command();
    cmd.env("ONESHTEST_BRAVE_KEY", "unit-brave-secret");
    cmd.args(["search", "brave", "query"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    let stdout = stdout_str(&out);
    assert!(
        stdout.contains("Brave Hit") && stdout.contains("brave snippet"),
        "{stdout}"
    );
    assert!(*seen_auth.lock().unwrap());
    assert!(!stdout.contains("unit-brave-secret"));

    // Run a normal main turn with search configured and inspect the request.
    let mut cmd = env.base_command();
    cmd.args(["-p", "main turn"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    assert_eq!(stdout_str(&out).trim(), "main answer");
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());

    // Prompt/tool snapshot invariant (search configuration never edits these).
    assert_eq!(
        onesh::prompt::SYSTEM_PROMPT,
        "You are an agent in a minimal loop: the harness sends this conversation, executes your tool calls, and appends results. Nothing else is prescribed. Complete the task efficiently and accurately.\nTool: bash (persistent Bash shell; optional timeout_s).\nHelpers: instructions, agent, search.\nEach result appends a [m] meter: turn, ctx/cache, totals/cost, elapsed.\nBe concise; batch commands and stop once provided tests pass, without extra stress tests.\nA reply without a tool call ends the task; state briefly what was produced and where."
    );
    assert_eq!(
        onesh::prompt::bash_tool_definition()["function"]["name"],
        "bash"
    );
}

// ---------------------------------------------------------------------------
// TUI (tmux)
// ---------------------------------------------------------------------------

struct Tmux {
    sock: String,
    session: String,
}

impl Tmux {
    fn new(sock: &str) -> Self {
        Self {
            sock: sock.to_string(),
            session: "tui".to_string(),
        }
    }
    fn args(&self, sub: &[&str]) -> Command {
        let mut c = Command::new("tmux");
        c.args(["-f", "/dev/null", "-L"]).arg(&self.sock).args(sub);
        c
    }
    fn run(&self, sub: &[&str]) -> std::process::Output {
        self.args(sub).output().expect("tmux command")
    }
    fn capture(&self) -> String {
        let out = self.run(&["capture-pane", "-p", "-S", "-200", "-t", &self.session]);
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
    fn send_literal(&self, text: &str) {
        let _ = self.run(&["send-keys", "-t", &self.session, "-l", text]);
    }
    fn send_key(&self, key: &str) {
        let _ = self.run(&["send-keys", "-t", &self.session, key]);
    }
    fn wait_for(&self, needle: &str, timeout: Duration) -> String {
        let start = Instant::now();
        loop {
            let cap = self.capture();
            if cap.contains(needle) {
                return cap;
            }
            if start.elapsed() > timeout {
                panic!("timed out waiting for {:?} in tmux pane:\n{}", needle, cap);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fn pane_alive(&self) -> bool {
        self.run(&["has-session", "-t", &self.session])
            .status
            .success()
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let _ = self.run(&["kill-server"]);
    }
}

fn has_prompt(cap: &str) -> bool {
    cap.lines()
        .any(|l| l.trim_end() == ">" || l.starts_with("> "))
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[test]
fn tui_tmux_inline_flow_multiline_resize_stats_and_slash_commands() {
    if Command::new("tmux").arg("-V").output().is_err() {
        eprintln!("skipping TUI test: tmux not available");
        return;
    }
    let env = TestEnv::new();
    let prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let ph = prompts.clone();
    let compaction_calls = Arc::new(AtomicUsize::new(0));
    let cc = compaction_calls.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_, req| match classify_request(req) {
            RequestKind::Compaction => {
                cc.fetch_add(1, Ordering::SeqCst);
                mock_text_response(
                    "Compacted summary of the first turn.",
                    Some(mock_usage(500, 30, Some(400), Some(100))),
                )
            }
            RequestKind::Judge => mock_text_response("{\"met\":true,\"missing\":[]}", None),
            RequestKind::Main => {
                let msgs = body_messages(req);
                let last = msgs.last().cloned().unwrap_or(Value::Null);
                let last_role = last["role"].as_str().unwrap_or("");
                let last_content = last["content"].as_str().unwrap_or("");
                if last_role == "user" {
                    ph.lock().unwrap().push(last_content.to_string());
                    if last_content == "hello" {
                        mock_tool_call_response(
                            "t1",
                            "echo tui-ok",
                            false,
                            Some(mock_usage(100, 20, Some(80), Some(20))),
                        )
                    } else if last_content.contains("line1") {
                        mock_text_response(
                            "multiline received",
                            Some(mock_usage(150, 10, None, None)),
                        )
                    } else {
                        mock_text_response("generic reply", None)
                    }
                } else if last_role == "tool" {
                    mock_text_response(
                        "assistant reply ok",
                        Some(mock_usage(140, 12, Some(110), Some(30))),
                    )
                } else {
                    mock_text_response("unexpected", None)
                }
            }
        })
        .await
    });
    // Compact thresholds tiny so /compact has older messages.
    env.mock_config(&server.base_url, "");

    let sock = format!("onesh-tui-{}", std::process::id());
    let tmux = Tmux::new(&sock);
    let command = format!(
        "env -i PATH=/usr/bin:/bin TERM=xterm-256color LANG=C.UTF-8 HOME={} XDG_CONFIG_HOME={} XDG_DATA_HOME={} XDG_STATE_HOME={} XDG_CACHE_HOME={} {}",
        shell_quote(&env.home.to_string_lossy()),
        shell_quote(&env.config_home.to_string_lossy()),
        shell_quote(&shared_data_home().to_string_lossy()),
        shell_quote(&env.state_home.to_string_lossy()),
        shell_quote(&env.cache_home.to_string_lossy()),
        shell_quote(&onesh_bin().to_string_lossy()),
    );
    let out = tmux.run(&[
        "new-session",
        "-d",
        "-s",
        "tui",
        "-x",
        "100",
        "-y",
        "30",
        &command,
    ]);
    assert!(
        out.status.success(),
        "tmux new-session failed: {}",
        stderr_str(&out)
    );

    // Initial UI: welcome, input prompt, and missing stats rendered as "—".
    let cap = tmux.wait_for("OneSH v0.1", Duration::from_secs(15));
    assert!(cap.contains("ctx —"), "missing context shows —:\n{cap}");
    assert!(cap.contains("cache —"), "missing cache shows —:\n{cap}");
    assert!(cap.contains("est —"), "missing cost shows —:\n{cap}");
    assert!(has_prompt(&cap), "input prompt visible:\n{cap}");

    // Submit a normal prompt; tool call + final answer flow through.
    tmux.send_literal("hello");
    tmux.send_key("Enter");
    let cap = tmux.wait_for("assistant reply ok", Duration::from_secs(20));
    assert_eq!(
        cap.matches("assistant reply ok").count(),
        1,
        "streamed final answer must not be printed twice:\n{cap}"
    );
    assert!(
        cap.contains("echo tui-ok") || cap.contains("tui-ok"),
        "tool progress:\n{cap}"
    );
    // Stats now show cumulative reported usage/cache hit rate and cost.
    let cap = tmux.wait_for("cache 79.2%", Duration::from_secs(10));
    assert!(cap.contains("ctx 140/64000"), "stats context:\n{cap}");
    assert!(cap.contains("est $0.0000"), "estimated cost shown:\n{cap}");

    // Multi-line input using Ctrl+J (raw-mode newline) and resize.
    let _ = tmux.run(&["resize-window", "-t", "tui", "-x", "70", "-y", "22"]);
    std::thread::sleep(Duration::from_millis(300));
    let cap = tmux.capture();
    assert!(
        has_prompt(&cap),
        "input remains visible after resize:\n{cap}"
    );
    assert!(
        cap.contains("cache 79.2%"),
        "stats remains visible after resize:\n{cap}"
    );
    tmux.send_literal("line1");
    tmux.send_key("C-j");
    tmux.send_literal("line2");
    std::thread::sleep(Duration::from_millis(150));
    let cap = tmux.capture();
    assert!(
        cap.contains("line1") && cap.contains("line2"),
        "multi-line input visible:\n{cap}"
    );
    tmux.send_key("Enter");
    let _ = tmux.wait_for("multiline received", Duration::from_secs(15));
    {
        let ps = prompts.lock().unwrap();
        assert!(
            ps.iter().any(|p| p == "line1\nline2"),
            "multi-line prompt must be sent intact; prompts={ps:?}"
        );
        assert!(ps.iter().any(|p| p == "hello"));
    }

    // Slash commands.
    tmux.send_literal("/help");
    tmux.send_key("Enter");
    let _ = tmux.wait_for("Commands: /help", Duration::from_secs(10));
    tmux.send_literal("/stats");
    tmux.send_key("Enter");
    let _ = tmux.wait_for("requests=", Duration::from_secs(10));
    tmux.send_literal("/config");
    tmux.send_key("Enter");
    let _ = tmux.wait_for("config file:", Duration::from_secs(10));
    tmux.send_literal("/model");
    tmux.send_key("Enter");
    let _ = tmux.wait_for("current model: mock/mock-model", Duration::from_secs(10));
    tmux.send_literal("/model mock/mock-model-2");
    tmux.send_key("Enter");
    let _ = tmux.wait_for(
        "model switched to mock/mock-model-2",
        Duration::from_secs(10),
    );
    tmux.send_literal("/compact");
    tmux.send_key("Enter");
    let _ = tmux.wait_for("summarized", Duration::from_secs(15));
    assert!(compaction_calls.load(Ordering::SeqCst) >= 1);
    tmux.send_literal("/goal");
    tmux.send_key("Enter");
    let _ = tmux.wait_for("no goal set", Duration::from_secs(10));
    let initial_session_id = env
        .session_files()
        .first()
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .unwrap()
        .to_string();
    tmux.send_literal("/new");
    tmux.send_key("Enter");
    let _ = tmux.wait_for("started new session", Duration::from_secs(15));
    tmux.send_literal("/resume");
    tmux.send_key("Enter");
    let _ = tmux.wait_for("Available sessions", Duration::from_secs(10));

    // At least two sessions exist now (initial + /new); actual /resume restores
    // the original session (and its model) in the TUI.
    assert!(env.session_files().len() >= 2);
    tmux.send_literal(&format!("/resume {initial_session_id}"));
    tmux.send_key("Enter");
    let _ = tmux.wait_for("resumed session", Duration::from_secs(15));

    // Quit restores the terminal and exits the TUI process.
    tmux.send_literal("/quit");
    tmux.send_key("Enter");
    let start = Instant::now();
    while tmux.pane_alive() {
        if start.elapsed() > Duration::from_secs(10) {
            let cap = tmux.capture();
            panic!("TUI did not exit after /quit:\n{cap}");
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    drop(tmux);
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn non_tty_without_prompt_and_json_without_prompt_fail_cleanly() {
    let env = TestEnv::new();
    let server = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(async { MockServer::start(|_, _| mock_text_response("x", None)).await });
    env.mock_config(&server.base_url, "");
    let mut cmd = env.base_command();
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = stderr_str(&out);
    assert!(err.contains("not a TTY"), "{err}");
    assert!(stdout_str(&out).is_empty());

    let mut cmd = env.base_command();
    cmd.arg("--json");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr_str(&out).contains("not a TTY") || stderr_str(&out).contains("--json"));
    assert_eq!(server.count(), 0);
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}
