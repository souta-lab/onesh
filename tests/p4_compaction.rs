//! P4 compaction tests: automatic multi-compaction across a goal task,
//! context-length retry (API request only), split summaries, and tool-pair
//! preservation.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::*;
use serde_json::{json, Value};

fn assistant_tool_pairs_intact(req: &MockRequest) -> bool {
    let msgs = body_messages(req);
    let mut i = 0;
    while i < msgs.len() {
        if msgs[i]["role"] == "assistant" {
            if let Some(calls) = msgs[i]["tool_calls"].as_array() {
                if !calls.is_empty() {
                    let mut need: Vec<String> = calls
                        .iter()
                        .map(|c| c["id"].as_str().unwrap_or("").to_string())
                        .collect();
                    let mut j = i + 1;
                    while j < msgs.len() && msgs[j]["role"] == "tool" {
                        if let Some(id) = msgs[j]["tool_call_id"].as_str() {
                            need.retain(|x| x != id);
                        }
                        j += 1;
                    }
                    if !need.is_empty() {
                        return false;
                    }
                }
            }
        }
        i += 1;
    }
    true
}

#[test]
fn auto_compaction_twice_then_goal_check_preserves_goal_context() {
    let env = TestEnv::new();
    let goal_text = "Create evidence.txt and finish the long task.";
    fs::write(env.workspace.join("GOAL.md"), goal_text).unwrap();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let compaction_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let cp = compaction_prompts.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Compaction => {
                let ups = user_prompts(req);
                cp.lock().unwrap().push(ups.join("\n"));
                mock_text_response(
                    "SUMMARY: goal retained; evidence.txt planned; step history condensed.",
                    Some(mock_usage(500, 30, Some(400), Some(100))),
                )
            }
            RequestKind::Judge => mock_text_response(
                "```json\n{\"met\": true, \"missing\": []}\n```",
                Some(mock_usage(200, 10, None, None)),
            ),
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    mock_tool_call_response(
                        "c0",
                        "echo evidence > evidence.txt; python3 -c \"print('STEP0 ' + 'x'*4000)\"",
                        false,
                        Some(mock_usage(300, 40, Some(100), Some(200))),
                    )
                } else if n <= 4 {
                    mock_tool_call_response(
                        &format!("c{n}"),
                        &format!("python3 -c \"print('STEP{n} ' + 'x'*4000)\""),
                        false,
                        Some(mock_usage(800 + n as u64 * 100, 30, Some(500), Some(300))),
                    )
                } else {
                    mock_text_response(
                        "Long task complete; evidence.txt created and verified.",
                        Some(mock_usage(1200, 20, Some(900), Some(300))),
                    )
                }
            }
        })
        .await
    });
    // Small window: threshold=2000 tokens, reserve=1000, keep_recent<=600.
    env.mock_config_limit(
        &server.base_url,
        4000,
        "[compact]\nstrategy = \"auto\"\nthreshold = 0.5\nreserve_tokens = 16384\nkeep_recent_tokens = 600\n",
    );
    let mut cmd = env.base_command();
    cmd.args([
        "--goal",
        "GOAL.md",
        "--check",
        "test -f evidence.txt",
        "--json",
    ]);
    let out = run(&mut cmd);
    let stderr = stderr_str(&out);
    assert!(out.status.success(), "stderr={stderr}");
    let v: Value = serde_json::from_str(&stdout_str(&out)).unwrap();
    assert_eq!(v["goal_status"], "met");
    assert_eq!(v["attempts"], 1);
    assert_eq!(
        fs::read_to_string(env.workspace.join("evidence.txt"))
            .unwrap()
            .trim(),
        "evidence"
    );

    let sessions = env.session_files();
    let text = fs::read_to_string(&sessions[0]).unwrap();
    let events: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let compactions: Vec<&Value> = events
        .iter()
        .filter(|e| e["kind"] == "compaction")
        .collect();
    assert!(
        compactions.len() >= 2,
        "expected at least 2 compactions, got {}: {stderr}",
        compactions.len()
    );
    for c in &compactions {
        assert_eq!(c["strategy"], "summary");
        assert!(c["post_tokens"].as_u64().unwrap() < c["pre_tokens"].as_u64().unwrap());
        assert_eq!(c["trigger"], "auto");
        assert!(c["summary_calls"].as_u64().unwrap() >= 1);
    }
    // Goal content/context was handed to compaction summarization.
    let prompts = compaction_prompts.lock().unwrap();
    assert!(!prompts.is_empty());
    assert!(
        prompts
            .iter()
            .any(|p| p.contains("Active goal") && p.contains(goal_text)),
        "compaction prompt should carry active goal: {prompts:?}"
    );
    // --check alone is the whole completion condition: check exit 0 => met,
    // and no Judge request is made.
    let checks: Vec<&Value> = events.iter().filter(|e| e["kind"] == "check").collect();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["exit_code"], 0);
    let judges: Vec<&Value> = events.iter().filter(|e| e["kind"] == "judge").collect();
    assert!(judges.is_empty(), "--check-only must not call the Judge");
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| classify_request(r) == RequestKind::Judge)
            .count(),
        0
    );
    let goal_status = events
        .iter()
        .rev()
        .find(|e| e["kind"] == "goal_status")
        .unwrap();
    assert_eq!(goal_status["status"], "met");

    // Every main request must never split an assistant tool call from results,
    // and requests after compaction must include the summary message.
    let reqs = server.requests();
    let mut main_requests = 0;
    let mut saw_summary_in_main = false;
    for r in &reqs {
        if classify_request(r) == RequestKind::Main {
            main_requests += 1;
            assert!(
                assistant_tool_pairs_intact(r),
                "tool call/result pair split in main request {main_requests}"
            );
            if body_messages(r).iter().any(|m| {
                m["content"]
                    .as_str()
                    .unwrap_or("")
                    .contains("[Compacted conversation summary]")
            }) {
                saw_summary_in_main = true;
            }
        }
    }
    assert!(main_requests >= 5);
    assert!(
        saw_summary_in_main,
        "model request after compaction must include summary"
    );
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn context_length_error_compacts_and_retries_api_request_only() {
    let env = TestEnv::new();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let compaction_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let cp = compaction_prompts.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Compaction => {
                cp.lock().unwrap().push(user_prompts(req).join("\n"));
                mock_text_response("RECOVERY SUMMARY", Some(mock_usage(100, 10, None, None)))
            }
            RequestKind::Judge => mock_text_response("{\"met\":true,\"missing\":[]}", None),
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                match n {
                    0 => mock_tool_call_response(
                        "side",
                        "echo run >> counter.txt; python3 -c \"print('x'*3000)\"",
                        false,
                        Some(mock_usage(100, 10, Some(50), Some(50))),
                    ),
                    1 => MockResponse::status(
                        400,
                        "This model's maximum context length is 4000 tokens",
                    ),
                    _ => mock_text_response(
                        "recovered after context compaction",
                        Some(mock_usage(200, 10, Some(150), Some(50))),
                    ),
                }
            }
        })
        .await
    });
    // Default context limit 64000 -> auto compaction will not trigger; the mock
    // forces a context-length HTTP error instead.
    env.mock_config(&server.base_url, "[tools]\nmax_retries = 0\n");
    let mut cmd = env.base_command();
    cmd.args(["-p", "force context error"]);
    let out = run(&mut cmd);
    let stderr = stderr_str(&out);
    assert!(out.status.success(), "stderr={stderr}");
    assert_eq!(
        stdout_str(&out).trim(),
        "recovered after context compaction"
    );
    // The side-effecting command executed exactly once (request retry did not
    // re-execute tools).
    let counter = fs::read_to_string(env.workspace.join("counter.txt")).unwrap();
    assert_eq!(
        counter.lines().count(),
        1,
        "tool side effect must run once: {counter:?}"
    );
    let sessions = env.session_files();
    let text = fs::read_to_string(&sessions[0]).unwrap();
    let events: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let comp: Vec<&Value> = events
        .iter()
        .filter(|e| e["kind"] == "compaction")
        .collect();
    assert_eq!(comp.len(), 1);
    assert_eq!(comp[0]["trigger"], "context_error");
    let main_reqs: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| classify_request(r) == RequestKind::Main)
        .collect();
    assert_eq!(
        main_reqs.len(),
        3,
        "tool request, context error, retried request"
    );
    let retried_msgs = body_messages(&main_reqs[2]);
    assert!(
        retried_msgs.iter().any(|m| m["content"]
            .as_str()
            .unwrap_or("")
            .contains("[Compacted conversation summary]")),
        "retried API request must carry compaction summary"
    );
    assert!(assistant_tool_pairs_intact(&main_reqs[2]));
    assert!(!compaction_prompts.lock().unwrap().is_empty());
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn split_summarization_handles_oversized_older_segment() {
    // Directly exercise compaction with a long older segment so multiple
    // summary calls are required (split summarization).
    let base = tempfile::TempDir::new().unwrap();
    let shared = base.path().join("shared");
    fs::create_dir_all(&shared).unwrap();
    let paths = onesh::paths::XdgPaths {
        config: base.path().join("cfg"),
        data: base.path().join("data"),
        state: base.path().join("state"),
        cache: base.path().join("cache"),
    };
    paths.ensure_base_dirs().unwrap();
    let compaction_requests = Arc::new(AtomicUsize::new(0));
    let cr = compaction_requests.clone();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(async {
        MockServer::start(move |_idx, req| {
            if classify_request(req) == RequestKind::Compaction {
                cr.fetch_add(1, Ordering::SeqCst);
                mock_text_response(
                    "partial/merged summary preserving requirements",
                    Some(mock_usage(100, 10, None, None)),
                )
            } else {
                mock_text_response("unexpected", None)
            }
        })
        .await
    });
    let mut cfg = onesh::config::Config {
        model: Some("mock/mock-model".into()),
        models: onesh::config::ModelsConfig {
            refresh_hours: 0,
            ..Default::default()
        },
        compact: onesh::config::CompactConfig {
            threshold: 0.5,
            keep_recent_tokens: 500,
            ..Default::default()
        },
        ..Default::default()
    };
    cfg.providers.insert(
        "mock".into(),
        onesh::config::ProviderConfig {
            base_url: Some(server.base_url.clone()),
            auth: Some("none".into()),
            ..Default::default()
        },
    );
    cfg.models.overrides.insert(
        "mock/mock-model".into(),
        onesh::config::ModelInfo {
            context_limit: Some(1600),
            ..Default::default()
        },
    );
    let model = rt
        .block_on(onesh::provider::resolve_model(
            &cfg,
            &paths,
            "mock/mock-model",
        ))
        .unwrap();
    let client = rt
        .block_on(onesh::provider::ProviderClient::new(model, 0, None))
        .unwrap();
    let mut log =
        onesh::session::SessionLog::create(None, base.path(), Some("s".into()), true).unwrap();
    let long_user = format!(
        "USER REQUIREMENTS: {}",
        "alpha beta gamma delta ".repeat(200)
    );
    let messages = vec![
        onesh::provider::ChatMessage::user(long_user),
        onesh::provider::ChatMessage::assistant(
            None,
            None,
            Some(vec![onesh::provider::ToolCall {
                id: "t1".into(),
                kind: "function".into(),
                function: onesh::provider::FunctionCall {
                    name: "bash".into(),
                    arguments: "{\"command\":\"echo hi\"}".into(),
                },
            }]),
        ),
        onesh::provider::ChatMessage::tool("t1", "hi"),
    ];
    let seqs = vec![1u64, 2, 3];
    let outcome = rt
        .block_on(onesh::compact::compact(onesh::compact::CompactRequest {
            client: &client,
            log: &mut log,
            messages: &messages,
            message_seqs: &seqs,
            context_limit: 1600,
            cfg: &cfg.compact,
            trigger: "context_error",
            keep_recent_override: Some(0),
            goal_context: Some("Keep the completion condition intact"),
            workspace_root: base.path(),
        }))
        .expect("split compaction should succeed");
    assert!(
        outcome.summary_calls >= 2,
        "long older segment should require split/merged summary calls, got {}",
        outcome.summary_calls
    );
    assert_eq!(
        compaction_requests.load(Ordering::SeqCst),
        outcome.summary_calls
    );
    assert!(outcome.post_tokens < outcome.pre_tokens);
    // Kept newest group is the assistant tool call + its tool result (not split).
    assert_eq!(
        outcome.messages.len(),
        3,
        "summary + kept assistant/tool pair"
    );
    assert_eq!(outcome.messages[1].role, "assistant");
    assert_eq!(outcome.messages[2].role, "tool");
    assert_eq!(outcome.messages[2].tool_call_id.as_deref(), Some("t1"));
    let ev = log.events.last().unwrap();
    assert_eq!(ev.kind, "compaction");
    assert_eq!(
        ev.get_u64("summary_calls").unwrap(),
        outcome.summary_calls as u64
    );
    assert!(ev.get_str("summary").unwrap().contains("summary"));
    rt.block_on(server.stop());
}

#[test]
fn manual_compaction_requires_older_messages_and_keeps_tool_pairs() {
    // Unit-level check for grouping invariants already exercised above.
    let msgs = vec![
        onesh::provider::ChatMessage::user("a".repeat(400)),
        onesh::provider::ChatMessage::assistant(
            None,
            None,
            Some(vec![onesh::provider::ToolCall {
                id: "x".into(),
                kind: "function".into(),
                function: onesh::provider::FunctionCall {
                    name: "bash".into(),
                    arguments: json!({"command":"echo hi"}).to_string(),
                },
            }]),
        ),
        onesh::provider::ChatMessage::tool("x", "hi"),
        onesh::provider::ChatMessage::assistant(Some("done".into()), None, None),
    ];
    let groups = onesh::compact::group_messages(&msgs);
    assert_eq!(groups, vec![vec![0], vec![1, 2], vec![3]]);
    assert!(onesh::compact::validate_no_split_tool_pairs(&msgs));
    let mut map = BTreeMap::new();
    map.insert("k", "v");
    assert_eq!(map.get("k"), Some(&"v"));
}
