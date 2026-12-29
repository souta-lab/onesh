//! P4 Goal tests: --check gating, independent Judge, resume/stagnation limits,
//! judge errors, double-injection prevention.

mod common;

use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::*;
use serde_json::Value;

fn read_events(env: &TestEnv) -> (String, Vec<Value>) {
    let sessions = env.session_files();
    assert!(!sessions.is_empty(), "no session files");
    let path = sessions.last().unwrap();
    let id = path.file_stem().unwrap().to_str().unwrap().to_string();
    let text = fs::read_to_string(path).unwrap();
    let events = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid jsonl"))
        .collect();
    (id, events)
}

#[test]
fn check_only_success_does_not_call_judge_and_injects_goal_once() {
    let env = TestEnv::new();
    let goal = "Create ok.txt and make sure the verification succeeds.";
    fs::write(env.workspace.join("GOAL.md"), goal).unwrap();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    mock_tool_call_response("c1", "echo verified > ok.txt", false, None)
                } else {
                    mock_text_response("Created ok.txt and verified it.", None)
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "");
    let mut cmd = env.base_command();
    cmd.args(["--goal", "GOAL.md", "--check", "test -f ok.txt", "--json"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    let v: Value = serde_json::from_str(&stdout_str(&out)).unwrap();
    assert_eq!(v["goal_status"], "met");
    assert_eq!(v["attempts"], 1);
    assert_eq!(v["exit_code"], 0);
    assert!(env.workspace.join("ok.txt").is_file());
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| classify_request(r) == RequestKind::Judge)
            .count(),
        0,
        "--check alone must not call Judge"
    );
    let (_id, events) = read_events(&env);
    let goal_events: Vec<&Value> = events.iter().filter(|e| e["kind"] == "goal").collect();
    assert_eq!(goal_events.len(), 1);
    assert_eq!(goal_events[0]["content"], goal);
    assert!(goal_events[0]["content_hash"].as_str().unwrap().len() >= 32);
    let goal_inits: Vec<&Value> = events
        .iter()
        .filter(|e| e["kind"] == "user" && e["source"] == "goal_init")
        .collect();
    assert_eq!(goal_inits.len(), 1);
    assert_eq!(goal_inits[0]["content"], goal);
    let checks: Vec<&Value> = events.iter().filter(|e| e["kind"] == "check").collect();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["exit_code"], 0);
    assert_eq!(checks[0]["command"], "test -f ok.txt");
    let statuses: Vec<&str> = events
        .iter()
        .filter(|e| e["kind"] == "goal_status")
        .map(|e| e["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, vec!["met"]);
    // Goal content was passed to the model once, not duplicated in messages.
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    let first_msgs = body_messages(&reqs[0]);
    assert_eq!(
        first_msgs
            .iter()
            .filter(|m| m["content"].as_str() == Some(goal))
            .count(),
        1
    );
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn failing_check_skips_judge_then_resume_after_fix_passes_judge() {
    let env = TestEnv::new();
    fs::write(env.workspace.join("GOAL.md"), "Create ok.txt and report.").unwrap();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let judge_count = Arc::new(AtomicUsize::new(0));
    let jc = judge_count.clone();
    let judge_reqs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let jr = judge_reqs.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                match n {
                    0 => mock_text_response("I have not created the file yet.", None),
                    1 => mock_tool_call_response("c1", "echo done > ok.txt", false, None),
                    _ => mock_text_response("Created ok.txt.", None),
                }
            }
            RequestKind::Judge => {
                jc.fetch_add(1, Ordering::SeqCst);
                if let Some(b) = &req.body_json {
                    jr.lock().unwrap().push(b.clone());
                }
                // Judge sees evidence that check passed; return fenced JSON.
                mock_text_response(
                    "```json\n{\"met\": true, \"missing\": []}\n```",
                    Some(mock_usage(300, 15, Some(200), Some(100))),
                )
            }
            RequestKind::Compaction => mock_text_response("summary", None),
        })
        .await
    });
    env.mock_config(
        &server.base_url,
        "[goal]\njudge = \"inherit\"\nmax_resumes = 5\nstagnation_limit = 5\n",
    );
    let mut cmd = env.base_command();
    cmd.args([
        "--goal",
        "GOAL.md",
        "--check",
        "test -f ok.txt",
        "--judge",
        "inherit",
        "--json",
    ]);
    let out = run(&mut cmd);
    let stderr = stderr_str(&out);
    assert!(out.status.success(), "stderr={stderr}");
    let v: Value = serde_json::from_str(&stdout_str(&out)).unwrap();
    assert_eq!(v["goal_status"], "met");
    assert_eq!(v["attempts"], 2);
    // Main: attempt1 final (no tool), attempt2 tool + final; check fails on
    // attempt1 so Judge must be called only once (attempt2).
    assert_eq!(main_count.load(Ordering::SeqCst), 3);
    assert_eq!(
        judge_count.load(Ordering::SeqCst),
        1,
        "judge gated by check exit 0"
    );
    let judge_body = judge_reqs.lock().unwrap().first().cloned().unwrap();
    assert_eq!(judge_body["model"], "mock-model", "default judge = inherit");
    assert!(
        judge_body.get("tools").is_none(),
        "judge must not expose bash tool"
    );
    let jmsgs = judge_body["messages"].as_array().unwrap();
    assert_eq!(jmsgs.len(), 2);
    assert_eq!(jmsgs[0]["role"], "system");
    assert!(jmsgs[0]["content"]
        .as_str()
        .unwrap()
        .starts_with("You are an independent goal judge"));
    let evidence = jmsgs[1]["content"].as_str().unwrap();
    assert!(evidence.contains("Create ok.txt and report."));
    assert!(evidence.contains("Created ok.txt."));
    assert!(evidence.contains("# Workspace diff"));
    assert!(evidence.contains("# Verification evidence"));
    assert!(evidence.contains("check command: test -f ok.txt"));
    assert!(evidence.contains("exit_code: 0"));

    let (_id, events) = read_events(&env);
    let checks: Vec<&Value> = events.iter().filter(|e| e["kind"] == "check").collect();
    assert_eq!(checks.len(), 2);
    assert_ne!(checks[0]["exit_code"], 0);
    assert_eq!(checks[1]["exit_code"], 0);
    let judges: Vec<&Value> = events.iter().filter(|e| e["kind"] == "judge").collect();
    assert_eq!(judges.len(), 1);
    assert_eq!(judges[0]["met"], true);
    let statuses: Vec<&str> = events
        .iter()
        .filter(|e| e["kind"] == "goal_status")
        .map(|e| e["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, vec!["not_met", "met"]);
    let followups: Vec<&Value> = events
        .iter()
        .filter(|e| e["kind"] == "user" && e["source"] == "goal_missing")
        .collect();
    assert_eq!(followups.len(), 1);
    let follow = followups[0]["content"].as_str().unwrap();
    assert!(follow.contains("不足条件"));
    assert!(follow.contains("verification command failed"));
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn judge_invalid_response_and_service_error_are_saved_as_judge_error() {
    // Invalid response
    let env = TestEnv::new();
    fs::write(env.workspace.join("GOAL.md"), "Do the thing.").unwrap();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(|_idx, req| match classify_request(req) {
            RequestKind::Main => mock_text_response("I did the thing.", None),
            RequestKind::Judge => mock_text_response("Looks good to me! No JSON here.", None),
            RequestKind::Compaction => mock_text_response("summary", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "[goal]\nmax_resumes = 5\n");
    let mut cmd = env.base_command();
    cmd.args(["--goal", "GOAL.md", "--json"]);
    let out = run(&mut cmd);
    assert_eq!(out.status.code(), Some(2), "judge invalid must exit 2");
    let v: Value = serde_json::from_str(&stdout_str(&out)).unwrap();
    assert_eq!(v["goal_status"], "judge_error");
    assert!(v["judge_error"]
        .as_str()
        .unwrap()
        .contains("invalid judge response"));
    let (_id, events) = read_events(&env);
    let judge = events.iter().find(|e| e["kind"] == "judge").unwrap();
    assert!(judge["met"].is_null());
    assert!(judge["error"]
        .as_str()
        .unwrap()
        .contains("invalid judge response"));
    let status = events
        .iter()
        .rev()
        .find(|e| e["kind"] == "goal_status")
        .unwrap();
    assert_eq!(status["status"], "judge_error");
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|r| classify_request(r) == RequestKind::Main)
            .count(),
        1,
        "judge error must stop without auto-resume"
    );
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());

    // Judge service error (HTTP 500, retries disabled)
    let env2 = TestEnv::new();
    fs::write(env2.workspace.join("GOAL.md"), "Do the thing.").unwrap();
    let server2 = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(|_idx, req| match classify_request(req) {
            RequestKind::Main => mock_text_response("I did the thing.", None),
            RequestKind::Judge => MockResponse::status(500, "judge service down"),
            RequestKind::Compaction => mock_text_response("summary", None),
        })
        .await
    });
    env2.mock_config(
        &server2.base_url,
        "[tools]\nmax_retries = 0\n[goal]\nmax_resumes = 5\n",
    );
    let mut cmd = env2.base_command();
    cmd.args(["--goal", "GOAL.md", "--json"]);
    let out = run(&mut cmd);
    assert_eq!(out.status.code(), Some(2));
    let v: Value = serde_json::from_str(&stdout_str(&out)).unwrap();
    assert_eq!(v["goal_status"], "judge_error");
    assert!(v["judge_error"].as_str().unwrap().contains("500"));
    let (_id, events) = read_events(&env2);
    let judge = events.iter().find(|e| e["kind"] == "judge").unwrap();
    assert!(judge["error"].as_str().unwrap().contains("500"));
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server2.stop());
}

#[test]
fn judge_model_override_uses_independent_history() {
    let env = TestEnv::new();
    let goal = "Independent judge check goal";
    fs::write(env.workspace.join("GOAL.md"), goal).unwrap();
    let judge_reqs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let jr = judge_reqs.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => mock_text_response("Final answer with evidence.", None),
            RequestKind::Judge => {
                if let Some(b) = &req.body_json {
                    jr.lock().unwrap().push(b.clone());
                }
                mock_text_response(
                    "{\"met\": true, \"missing\": []}",
                    Some(mock_usage(50, 5, None, None)),
                )
            }
            RequestKind::Compaction => mock_text_response("summary", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "[goal]\nmax_resumes = 2\n");
    let mut cmd = env.base_command();
    cmd.args(["--goal", "GOAL.md", "--judge", "mock/judge-model", "--json"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    let bodies = judge_reqs.lock().unwrap();
    assert_eq!(bodies.len(), 1);
    let body = &bodies[0];
    assert_eq!(body["model"], "judge-model");
    assert!(body.get("tools").is_none());
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2, "judge has independent 2-message history");
    let user = msgs[1]["content"].as_str().unwrap();
    assert!(user.contains(goal));
    assert!(user.contains("Final answer with evidence."));
    assert!(user.contains("# Workspace diff"));
    assert!(user.contains("# Verification evidence"));
    // Main request still uses the fixed bash tool definition.
    let main_req = server
        .requests()
        .into_iter()
        .find(|r| classify_request(r) == RequestKind::Main)
        .unwrap();
    let main_body = main_req.body_json.unwrap();
    assert_eq!(main_body["model"], "mock-model");
    assert_eq!(main_body["tools"][0]["function"]["name"], "bash");
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn stagnation_pauses_after_three_identical_reason_and_verification() {
    let env = TestEnv::new();
    fs::write(env.workspace.join("GOAL.md"), "Complete condition A.").unwrap();
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let judge_count = Arc::new(AtomicUsize::new(0));
    let jc = judge_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                mc.fetch_add(1, Ordering::SeqCst);
                mock_text_response("Same final answer.", None)
            }
            RequestKind::Judge => {
                jc.fetch_add(1, Ordering::SeqCst);
                mock_text_response(
                    "{\"met\": false, \"missing\": [\"Condition A is still unmet\"]}",
                    None,
                )
            }
            RequestKind::Compaction => mock_text_response("summary", None),
        })
        .await
    });
    env.mock_config(
        &server.base_url,
        "[goal]\nmax_resumes = 10\nstagnation_limit = 3\n",
    );
    let mut cmd = env.base_command();
    cmd.args(["--goal", "GOAL.md", "--json"]);
    let out = run(&mut cmd);
    assert_eq!(out.status.code(), Some(1), "stderr={}", stderr_str(&out));
    let v: Value = serde_json::from_str(&stdout_str(&out)).unwrap();
    assert_eq!(v["goal_status"], "stagnated");
    assert_eq!(v["attempts"], 3);
    assert_eq!(main_count.load(Ordering::SeqCst), 3);
    assert_eq!(judge_count.load(Ordering::SeqCst), 3);
    let (_id, events) = read_events(&env);
    let statuses: Vec<&str> = events
        .iter()
        .filter(|e| e["kind"] == "goal_status")
        .map(|e| e["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, vec!["not_met", "not_met", "stagnated"]);
    let last = events
        .iter()
        .rev()
        .find(|e| e["kind"] == "goal_status")
        .unwrap();
    assert_eq!(last["stagnation_count"], 3);
    let inits = events
        .iter()
        .filter(|e| e["kind"] == "user" && e["source"] == "goal_init")
        .count();
    assert_eq!(inits, 1);
    let followups = events
        .iter()
        .filter(|e| e["kind"] == "user" && e["source"] == "goal_missing")
        .count();
    assert_eq!(
        followups, 2,
        "followup only for attempts that actually resume"
    );
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn max_resumes_limits_attempts_and_injects_missing_conditions() {
    let env = TestEnv::new();
    fs::write(env.workspace.join("GOAL.md"), "Complete something.").unwrap();
    let judge_count = Arc::new(AtomicUsize::new(0));
    let jc = judge_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => mock_text_response("Attempt final answer.", None),
            RequestKind::Judge => {
                let n = jc.fetch_add(1, Ordering::SeqCst);
                mock_text_response(
                    &format!("{{\"met\": false, \"missing\": [\"Different reason {n}\"]}}"),
                    None,
                )
            }
            RequestKind::Compaction => mock_text_response("summary", None),
        })
        .await
    });
    env.mock_config(
        &server.base_url,
        "[goal]\nmax_resumes = 2\nstagnation_limit = 10\n",
    );
    let mut cmd = env.base_command();
    cmd.args(["--goal", "GOAL.md", "--json"]);
    let out = run(&mut cmd);
    assert_eq!(out.status.code(), Some(1));
    let v: Value = serde_json::from_str(&stdout_str(&out)).unwrap();
    assert_eq!(v["goal_status"], "max_resumes");
    assert_eq!(v["attempts"], 3);
    assert_eq!(judge_count.load(Ordering::SeqCst), 3);
    let (_id, events) = read_events(&env);
    let statuses: Vec<&str> = events
        .iter()
        .filter(|e| e["kind"] == "goal_status")
        .map(|e| e["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, vec!["not_met", "not_met", "max_resumes"]);
    let followups: Vec<&Value> = events
        .iter()
        .filter(|e| e["kind"] == "user" && e["source"] == "goal_missing")
        .collect();
    assert_eq!(followups.len(), 2);
    assert!(followups[0]["content"]
        .as_str()
        .unwrap()
        .contains("Different reason 0"));
    assert!(followups[1]["content"]
        .as_str()
        .unwrap()
        .contains("Different reason 1"));
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn resume_goal_prevents_double_injection_and_rejects_different_goal() {
    let env = TestEnv::new();
    let goal = "Reach the final condition after manual resume.";
    fs::write(env.workspace.join("GOAL.md"), goal).unwrap();
    let met = Arc::new(AtomicBool::new(false));
    let met_h = met.clone();
    let main_reqs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let mr = main_reqs.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                if let Some(b) = &req.body_json {
                    mr.lock().unwrap().push(b.clone());
                }
                mock_text_response("Final answer attempt.", None)
            }
            RequestKind::Judge => {
                if met_h.load(Ordering::SeqCst) {
                    mock_text_response("{\"met\": true, \"missing\": []}", None)
                } else {
                    mock_text_response(
                        "{\"met\": false, \"missing\": [\"Need manual resume\"]}",
                        None,
                    )
                }
            }
            RequestKind::Compaction => mock_text_response("summary", None),
        })
        .await
    });
    // First run stops at max_resumes=0 after the first failed attempt.
    env.mock_config(
        &server.base_url,
        "[goal]\nmax_resumes = 0\nstagnation_limit = 10\n",
    );
    let mut cmd = env.base_command();
    cmd.args(["--goal", "GOAL.md", "--json"]);
    let out = run(&mut cmd);
    assert_eq!(out.status.code(), Some(1), "stderr={}", stderr_str(&out));
    let v: Value = serde_json::from_str(&stdout_str(&out)).unwrap();
    assert_eq!(v["goal_status"], "max_resumes");
    let (session_id, events) = read_events(&env);
    assert_eq!(events.iter().filter(|e| e["kind"] == "goal").count(), 1);
    assert_eq!(
        events
            .iter()
            .filter(|e| e["kind"] == "user" && e["source"] == "goal_init")
            .count(),
        1
    );

    // Raise max_resumes, mark judge met, and resume without --goal/-p.
    met.store(true, Ordering::SeqCst);
    env.mock_config(
        &server.base_url,
        "[goal]\nmax_resumes = 5\nstagnation_limit = 10\n",
    );
    let mut resume = env.base_command();
    resume.args(["--resume", &session_id, "--json"]);
    let out = run(&mut resume);
    let stderr = stderr_str(&out);
    assert!(out.status.success(), "stderr={stderr}");
    let v: Value = serde_json::from_str(&stdout_str(&out)).unwrap();
    assert_eq!(v["goal_status"], "met");
    assert_eq!(v["attempts"], 2, "resume continues attempt numbering");
    let (_id, events2) = read_events(&env);
    assert_eq!(events2.iter().filter(|e| e["kind"] == "goal").count(), 1);
    assert_eq!(
        events2
            .iter()
            .filter(|e| e["kind"] == "user" && e["source"] == "goal_init")
            .count(),
        1,
        "goal must not be injected twice on resume"
    );
    let statuses: Vec<&str> = events2
        .iter()
        .filter(|e| e["kind"] == "goal_status")
        .map(|e| e["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, vec!["max_resumes", "met"]);
    // Followup for manual resume carries the stored missing condition.
    let followups: Vec<&Value> = events2
        .iter()
        .filter(|e| e["kind"] == "user" && e["source"] == "goal_missing")
        .collect();
    assert_eq!(followups.len(), 1);
    assert!(followups[0]["content"]
        .as_str()
        .unwrap()
        .contains("Need manual resume"));
    // First resumed main request still has the goal as exactly one user message.
    let reqs = main_reqs.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let resumed_msgs = reqs[1]["messages"].as_array().unwrap();
    let goal_occurrences = resumed_msgs
        .iter()
        .filter(|m| m["content"].as_str() == Some(goal))
        .count();
    assert_eq!(
        goal_occurrences, 1,
        "goal content not duplicated in resumed history"
    );
    assert!(resumed_msgs.iter().any(|m| m["content"]
        .as_str()
        .unwrap_or("")
        .contains("Need manual resume")));

    // Resuming with a different goal file must fail without mutating the goal.
    fs::write(
        env.workspace.join("OTHER.md"),
        "A completely different goal.",
    )
    .unwrap();
    let mut bad = env.base_command();
    bad.args(["--resume", &session_id, "--goal", "OTHER.md", "--json"]);
    let out = run(&mut bad);
    assert!(!out.status.success());
    assert!(
        stderr_str(&out).contains("already has a different goal"),
        "stderr={}",
        stderr_str(&out)
    );
    let (_id, events3) = read_events(&env);
    assert_eq!(events3.iter().filter(|e| e["kind"] == "goal").count(), 1);
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn config_goal_judge_setting_is_used_when_cli_omits_judge_flag() {
    let env = TestEnv::new();
    fs::write(env.workspace.join("GOAL.md"), "Config judge goal.").unwrap();
    let judge_reqs: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let jr = judge_reqs.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => mock_text_response("Done with evidence.", None),
            RequestKind::Judge => {
                if let Some(b) = &req.body_json {
                    jr.lock().unwrap().push(b.clone());
                }
                mock_text_response("{\"met\": true, \"missing\": []}", None)
            }
            RequestKind::Compaction => mock_text_response("summary", None),
        })
        .await
    });
    env.mock_config(
        &server.base_url,
        "[goal]\njudge = \"mock/config-judge\"\nmax_resumes = 2\n",
    );
    let mut cmd = env.base_command();
    cmd.args(["--goal", "GOAL.md", "--json"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    let v: Value = serde_json::from_str(&stdout_str(&out)).unwrap();
    assert_eq!(v["goal_status"], "met");
    let bodies = judge_reqs.lock().unwrap();
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["model"], "config-judge");
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}
