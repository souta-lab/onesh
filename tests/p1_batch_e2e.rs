//! P1 minimal execution system end-to-end tests (batch mode, mock provider).

mod common;

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use common::*;
use serde_json::Value;

#[test]
fn batch_edit_test_report_completes_and_logs_session() {
    let env = TestEnv::new();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    mock_tool_call_response(
                        "call-1",
                        "printf 'hello\\n' > note.txt && cat note.txt",
                        true,
                        Some(mock_usage(100, 20, Some(60), Some(40))),
                    )
                } else {
                    mock_text_response(
                        "Created note.txt and verified its contents.",
                        Some(mock_usage(150, 12, Some(130), Some(20))),
                    )
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "");
    let mut cmd = env.base_command();
    cmd.args(["-p", "Create note.txt with hello"]);
    let out = run(&mut cmd);
    let stdout = stdout_str(&out);
    let stderr = stderr_str(&out);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert_eq!(stdout.trim(), "Created note.txt and verified its contents.");
    assert!(
        stderr.contains("[tool]"),
        "progress must go to stderr: {stderr}"
    );
    assert!(
        stderr.contains("[assistant]"),
        "streamed assistant summary expected: {stderr}"
    );
    assert!(
        !stderr.contains("[tool] output:"),
        "default batch is quiet: {stderr}"
    );
    assert!(!stdout.contains("[tool]"));
    assert_eq!(
        fs::read_to_string(env.workspace.join("note.txt")).unwrap(),
        "hello\n"
    );

    let sessions = env.session_files();
    assert_eq!(sessions.len(), 1, "one session file expected");
    let text = fs::read_to_string(&sessions[0]).unwrap();
    let events: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid jsonl line"))
        .collect();
    let kinds: Vec<&str> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        vec!["session", "user", "assistant", "tool_result", "assistant"]
    );
    for (i, e) in events.iter().enumerate() {
        assert_eq!(e["seq"].as_u64().unwrap(), (i + 1) as u64);
        assert!(e.get("session_id").and_then(|v| v.as_str()).is_some());
    }
    let tool_result = &events[3];
    assert_eq!(tool_result["tool_call_id"], "call-1");
    assert_eq!(tool_result["exit_code"], 0);
    let content = tool_result["content"].as_str().unwrap();
    assert!(content.contains("hello"), "{content}");
    assert_eq!(events[2]["tool_calls"][0]["id"], "call-1");
    assert_eq!(events[4]["finish_reason"], "stop");

    // Verify what the provider actually received.
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    let body0 = reqs[0].body_json.as_ref().unwrap();
    assert_eq!(body0["model"], "mock-model");
    let tools = body0["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["function"]["name"], "bash");
    assert_eq!(
        body0["messages"][0]["content"].as_str().unwrap(),
        onesh::prompt::SYSTEM_PROMPT
    );
    assert_eq!(
        body0["messages"][1]["content"],
        "Create note.txt with hello"
    );
    let body1 = reqs[1].body_json.as_ref().unwrap();
    let msgs = body1["messages"].as_array().unwrap();
    assert_eq!(msgs.last().unwrap()["role"], "tool");
    assert_eq!(msgs.last().unwrap()["tool_call_id"], "call-1");
    assert!(msgs.last().unwrap()["content"]
        .as_str()
        .unwrap()
        .contains("hello"));
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn batch_verbose_shows_tool_output_preview() {
    let env = TestEnv::new();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    mock_tool_call_response(
                        "call-v",
                        "echo verbose-payload",
                        false,
                        Some(mock_usage(100, 20, Some(80), Some(20))),
                    )
                } else {
                    mock_text_response("verbose done", Some(mock_usage(120, 4, None, None)))
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "");
    let mut cmd = env.base_command();
    cmd.args(["--verbose", "-p", "show output"]);
    let out = run(&mut cmd);
    let stdout = stdout_str(&out);
    let stderr = stderr_str(&out);
    assert!(out.status.success(), "stdout={stdout}\nstderr={stderr}");
    assert_eq!(stdout.trim(), "verbose done");
    assert!(stderr.contains("[tool] output:"), "{stderr}");
    assert!(stderr.contains("verbose-payload"), "{stderr}");
    assert!(stderr.contains("[assistant]"), "{stderr}");
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn bash_timeout_s_and_status_meter_are_applied() {
    let env = TestEnv::new();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                match n {
                    0 => {
                        let args =
                            serde_json::json!({"command": "sleep 5", "timeout_s": 1}).to_string();
                        MockResponse::sse(sse_tool_call_stream(
                            "t1",
                            "bash",
                            &args,
                            false,
                            None,
                            Some(mock_usage(100, 20, Some(60), Some(40))),
                        ))
                    }
                    1 => {
                        let args =
                            serde_json::json!({"command": "echo ok", "timeout_s": 0}).to_string();
                        MockResponse::sse(sse_tool_call_stream(
                            "t2",
                            "bash",
                            &args,
                            false,
                            None,
                            Some(mock_usage(120, 10, Some(100), Some(20))),
                        ))
                    }
                    2 => mock_tool_call_response(
                        "t3",
                        "echo ok",
                        false,
                        Some(mock_usage(140, 10, Some(130), Some(10))),
                    ),
                    _ => mock_text_response(
                        "timeout and meter checked",
                        Some(mock_usage(160, 5, Some(150), Some(10))),
                    ),
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "");
    let mut cmd = env.base_command();
    cmd.args(["-p", "check timeout and meter"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    assert_eq!(stdout_str(&out).trim(), "timeout and meter checked");
    let sessions = env.session_files();
    let text = fs::read_to_string(&sessions[0]).unwrap();
    let events: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let timed = events
        .iter()
        .find(|e| e["kind"] == "tool_result" && e["tool_call_id"] == "t1")
        .unwrap();
    assert_eq!(timed["timed_out"], true);
    let timed_content = timed["content"].as_str().unwrap();
    assert!(
        timed_content.contains("command timed out"),
        "{timed_content}"
    );
    assert!(timed_content.contains("[m] t1 ctx "), "{timed_content}");
    assert!(timed_content.contains("(hit 60%)"), "{timed_content}");
    let invalid = events
        .iter()
        .find(|e| e["kind"] == "tool_result" && e["tool_call_id"] == "t2")
        .unwrap();
    assert!(invalid["content"]
        .as_str()
        .unwrap()
        .contains("timeout_s must be an integer between 1 and 86400"));
    let ok = events
        .iter()
        .find(|e| e["kind"] == "tool_result" && e["tool_call_id"] == "t3")
        .unwrap();
    assert_eq!(ok["exit_code"], 0);
    assert!(ok["content"].as_str().unwrap().contains("[m] t3 ctx "));
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn batch_json_output_includes_usage_stats() {
    let env = TestEnv::new();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    mock_tool_call_response(
                        "call-a",
                        "echo hi",
                        false,
                        Some(mock_usage(200, 30, Some(150), Some(50))),
                    )
                } else {
                    mock_text_response("done", Some(mock_usage(300, 10, Some(250), Some(50))))
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "");
    let mut cmd = env.base_command();
    cmd.args(["--json", "-p", "say hi"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    let v: Value = serde_json::from_str(&stdout_str(&out)).expect("json output");
    assert_eq!(v["final_answer"], "done");
    assert_eq!(v["model"], "mock/mock-model");
    assert_eq!(v["stats"]["input_tokens"], 500);
    assert_eq!(v["stats"]["output_tokens"], 40);
    assert_eq!(v["stats"]["cache_hit_tokens"], 400);
    assert_eq!(v["stats"]["cache_miss_tokens"], 100);
    let cost = v["stats"]["estimated_cost_usd"].as_f64().unwrap();
    assert!(cost > 0.0 && cost < 1.0, "cost={cost}");
    assert!(v["session_id"].as_str().is_some());
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn shell_state_persists_between_tool_calls_in_one_turn() {
    let env = TestEnv::new();
    fs::create_dir_all(env.workspace.join("sub")).unwrap();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                match n {
                    0 => mock_tool_call_response("c1", "cd sub; X=77; pwd", false, None),
                    1 => mock_tool_call_response("c2", "echo $X > state.txt; pwd", false, None),
                    _ => mock_text_response("state persisted", None),
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "");
    let mut cmd = env.base_command();
    cmd.args(["-p", "persist state"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    assert_eq!(stdout_str(&out).trim(), "state persisted");
    assert_eq!(
        fs::read_to_string(env.workspace.join("sub/state.txt"))
            .unwrap()
            .trim(),
        "77"
    );
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn shell_death_is_recorded_and_agent_continues_on_fresh_shell() {
    let env = TestEnv::new();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                match n {
                    0 => mock_tool_call_response("c1", "echo before; kill -9 $$", false, None),
                    1 => mock_tool_call_response("c2", "echo recovered-$((40+2))", false, None),
                    _ => mock_text_response("continued after shell death", None),
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "");
    let mut cmd = env.base_command();
    cmd.args(["-p", "survive shell death"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    assert_eq!(stdout_str(&out).trim(), "continued after shell death");

    let sessions = env.session_files();
    let text = fs::read_to_string(&sessions[0]).unwrap();
    let events: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let lost_tool = events
        .iter()
        .find(|e| e["kind"] == "tool_result" && e["tool_call_id"] == "c1")
        .unwrap();
    assert_eq!(lost_tool["state_lost"], true);
    assert!(lost_tool["exit_code"].is_null());
    assert!(lost_tool["error"]
        .as_str()
        .unwrap()
        .contains("state was lost"));
    let shell_state = events.iter().find(|e| e["kind"] == "shell_state").unwrap();
    assert_eq!(shell_state["lost"], true);
    let recovered = events
        .iter()
        .find(|e| e["kind"] == "tool_result" && e["tool_call_id"] == "c2")
        .unwrap();
    assert_eq!(recovered["exit_code"], 0);
    assert!(recovered["content"]
        .as_str()
        .unwrap()
        .contains("recovered-42"));
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn output_truncation_saves_full_artifact_and_event_is_stable() {
    let env = TestEnv::new();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // 4000 bytes > 2048 max_output_bytes configured below.
                    mock_tool_call_response(
                        "big",
                        "python3 -c \"print('A'*1000 + 'B'*1000 + 'C'*1000 + 'D'*1000)\"",
                        false,
                        None,
                    )
                } else {
                    mock_text_response("handled long output", None)
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "[tools]\nmax_output_bytes = 2048\n");
    let mut cmd = env.base_command();
    cmd.args(["-p", "long output"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    let sessions = env.session_files();
    let text = fs::read_to_string(&sessions[0]).unwrap();
    let events: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let tool = events.iter().find(|e| e["kind"] == "tool_result").unwrap();
    assert_eq!(tool["truncated"], true);
    let content = tool["content"].as_str().unwrap();
    assert!(
        content.contains("bytes of stdout omitted; full output saved to"),
        "{content}"
    );
    let artifact = tool["stdout_artifact"].as_str().unwrap().to_string();
    let full = fs::read_to_string(&artifact).unwrap();
    assert_eq!(full.trim().len(), 4000, "artifact must contain full output");
    assert!(content.contains("AAAA") && content.contains("DDDD"));
    // Stored content is the exact string sent to the model.
    let reqs = server.requests();
    let second = reqs
        .iter()
        .find(|r| {
            classify_request(r) == RequestKind::Main
                && r.body_json.as_ref().unwrap()["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["role"] == "tool")
        })
        .unwrap();
    let msgs = second.body_json.as_ref().unwrap()["messages"]
        .as_array()
        .unwrap();
    assert_eq!(msgs.last().unwrap()["content"].as_str().unwrap(), content);
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn first_sigint_cancels_current_command_and_agent_continues() {
    let env = TestEnv::new();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    mock_tool_call_response("sleeper", "sleep 30", false, None)
                } else {
                    mock_text_response("continued after interrupt", None)
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "");
    let mut cmd = env.base_command();
    cmd.args(["-p", "sleep then continue"]);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().expect("spawn onesh");
    // Wait until the tool command is running (mock got the first request).
    let start = std::time::Instant::now();
    while server.count() == 0 {
        if start.elapsed() > std::time::Duration::from_secs(10) {
            let _ = child.kill();
            panic!("mock never received request");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    unsafe {
        libc::kill(child.id() as i32, libc::SIGINT);
    }
    let out = child.wait_with_output().expect("wait");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "first SIGINT should cancel command and let agent continue; status={:?} stderr={stderr}",
        out.status
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "continued after interrupt"
    );
    let sessions = env.session_files();
    let text = fs::read_to_string(&sessions[0]).unwrap();
    let events: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let tool = events.iter().find(|e| e["kind"] == "tool_result").unwrap();
    assert_eq!(tool["exit_code"], 130);
    assert!(tool["content"].as_str().unwrap().contains("cancelled"));
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}
