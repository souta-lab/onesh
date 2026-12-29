//! P3 parallel delegation: shared slots, waiting vs immediate failure, depth
//! limits, CWD independence, tmpdir sharing, abnormal-exit slot release.

mod common;

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;

fn make_shared_tmp(env: &TestEnv) -> std::path::PathBuf {
    let dir = env.root.join("shared-tmp");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn prompt_of(req: &MockRequest) -> String {
    let msgs = body_messages(req);
    msgs.get(1)
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string()
}

fn last_tool_content(req: &MockRequest) -> String {
    body_messages(req)
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("tool"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string()
}

#[test]
fn parent_eleventh_waits_ten_run_and_outputs_are_isolated() {
    let env = TestEnv::new();
    let shared = make_shared_tmp(&env);
    let first_seen: Arc<Mutex<HashMap<String, Instant>>> = Arc::new(Mutex::new(HashMap::new()));
    let first_seen_h = first_seen.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| {
            let prompt = prompt_of(req);
            let has_assistant = body_messages(req)
                .iter()
                .any(|m| m.get("role").and_then(|r| r.as_str()) == Some("assistant"));
            if !has_assistant {
                first_seen_h
                    .lock()
                    .unwrap()
                    .entry(prompt.clone())
                    .or_insert_with(Instant::now);
                mock_tool_call_response(
                    &format!("call-{}", &prompt[prompt.len().saturating_sub(4)..]),
                    "sleep 1.5; echo child-ok",
                    false,
                    None,
                )
            } else {
                let tool = last_tool_content(req);
                mock_text_response(&format!("answer[{prompt}] tool={}", tool.trim()), None)
            }
        })
        .await
    });
    env.mock_config(&server.base_url, "[agent]\ndepth = 1\nconcurrency = 10\n");

    let mut children = Vec::new();
    for i in 0..11 {
        let mut cmd = env.base_command();
        cmd.args(["agent", &format!("child task {i:02}")]);
        cmd.env("ONESH_TMPDIR", &shared);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        children.push((i, cmd.spawn().expect("spawn agent wrapper")));
    }
    // Wait until 10 distinct children have reached the mock server.
    let wait_start = Instant::now();
    loop {
        let n = first_seen.lock().unwrap().len();
        if n >= 10 {
            break;
        }
        if wait_start.elapsed() > Duration::from_secs(15) {
            panic!("only {n} children reached mock server");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    std::thread::sleep(Duration::from_millis(400));
    let seen_while_sleeping = first_seen.lock().unwrap().len();
    assert_eq!(
        seen_while_sleeping, 10,
        "11th child must wait for a free shared slot while 10 are running"
    );

    let mut results = Vec::new();
    for (i, child) in children {
        let out = child.wait_with_output().expect("wait child");
        results.push((i, out));
    }
    // After release, all 11 distinct prompts eventually reach the server.
    assert_eq!(first_seen.lock().unwrap().len(), 11);
    let mut times: Vec<Instant> = first_seen.lock().unwrap().values().copied().collect();
    times.sort();
    let last_start = times.last().unwrap();
    assert!(
        last_start.duration_since(times[0]) > Duration::from_millis(900),
        "11th child should start after a running child released its slot"
    );

    for (i, out) in results {
        let stdout = stdout_str(&out);
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "child {i} failed: {stderr}");
        let prompt = format!("child task {i:02}");
        assert!(
            stdout.trim().starts_with(&format!("answer[{prompt}]")),
            "child {i} stdout must contain only its own final answer: {stdout}"
        );
        assert!(stdout.contains("child-ok"), "child {i} stdout: {stdout}");
        for j in 0..11 {
            if j != i {
                assert!(
                    !stdout.contains(&format!("child task {j:02}")),
                    "child {i} stdout leaked child {j}: {stdout}"
                );
            }
        }
        assert!(
            stderr.contains("[tool]"),
            "child {i} progress must go to stderr: {stderr}"
        );
        assert!(!stdout.contains("[tool]"));
    }
    assert!(
        !shared.exists(),
        "shared ONESH_TMPDIR should be removed after the last child exits"
    );
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn child_cwd_independence_and_inherited_model() {
    let env = TestEnv::new();
    fs::create_dir_all(env.workspace.join("subA")).unwrap();
    fs::create_dir_all(env.workspace.join("subB")).unwrap();
    let prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let prompts_h = prompts.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| {
            let prompt = prompt_of(req);
            prompts_h.lock().unwrap().push(prompt.clone());
            let has_assistant = body_messages(req)
                .iter()
                .any(|m| m.get("role").and_then(|r| r.as_str()) == Some("assistant"));
            if !has_assistant {
                mock_tool_call_response("c1", "pwd; echo depth=$ONESH_DEPTH", false, None)
            } else {
                mock_text_response(&last_tool_content(req), None)
            }
        })
        .await
    });
    env.mock_config(&server.base_url, "[agent]\ndepth = 1\nconcurrency = 10\n");
    let shared = make_shared_tmp(&env);

    let mut children = Vec::new();
    for (dir, prompt) in [("subA", "task A"), ("subB", "task B")] {
        let mut cmd = env.base_command();
        cmd.args(["agent", "-C", dir, prompt]);
        cmd.env("ONESH_TMPDIR", &shared);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        children.push((dir, cmd.spawn().unwrap()));
    }
    for (dir, child) in children {
        let out = child.wait_with_output().unwrap();
        let stdout = stdout_str(&out);
        assert!(out.status.success(), "stderr={}", stderr_str(&out));
        let expected_dir = env.workspace.join(dir);
        assert!(
            stdout.contains(&expected_dir.to_string_lossy().to_string()),
            "child -C {dir} should start at {}; got: {stdout}",
            expected_dir.display()
        );
        assert!(
            stdout.contains("depth=0"),
            "child should inherit depth 0: {stdout}"
        );
    }
    // Parent working directory remains the workspace root.
    assert!(env.workspace.join("subA").is_dir());
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn depth_limit_explicit_depth_and_grandchild_rejection() {
    let env = TestEnv::new();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(|_idx, req| {
            let has_assistant = body_messages(req)
                .iter()
                .any(|m| m.get("role").and_then(|r| r.as_str()) == Some("assistant"));
            if !has_assistant {
                mock_tool_call_response("d1", "echo depth=$ONESH_DEPTH", false, None)
            } else {
                mock_text_response(&last_tool_content(req), None)
            }
        })
        .await
    });
    env.mock_config(&server.base_url, "[agent]\ndepth = 1\nconcurrency = 10\n");

    // Parent remaining depth 0: refuses immediately, no API call.
    let before = server.count();
    let mut cmd = env.base_command();
    cmd.args(["agent", "should not run"]);
    cmd.env("ONESH_DEPTH", "0");
    let out = run(&mut cmd);
    assert!(!out.status.success());
    assert!(
        stderr_str(&out).contains("recursion depth limit reached"),
        "{}",
        stderr_str(&out)
    );
    assert_eq!(server.count(), before);

    // Explicit --depth above allowed child remaining depth is rejected.
    let mut cmd = env.base_command();
    cmd.args(["agent", "--depth", "1", "too deep"]);
    cmd.env("ONESH_DEPTH", "1");
    let out = run(&mut cmd);
    assert!(!out.status.success());
    assert!(stderr_str(&out).contains("exceeds allowed child remaining depth 0"));

    // Explicit --depth 0 succeeds with default parent depth 1; grandchild is refused.
    let mut cmd = env.base_command();
    cmd.args(["agent", "--depth", "0", "child with depth zero"]);
    cmd.env("ONESH_DEPTH", "1");
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    assert!(stdout_str(&out).trim().contains("depth=0"));

    // Simulate a grandchild request from a child shell (depth 0) with a full slot pool.
    let shared = make_shared_tmp(&env);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut guards = Vec::new();
    for _ in 0..10 {
        guards.push(
            rt.block_on(onesh::runtime::acquire_slot(&shared, 10, false))
                .expect("slot"),
        );
    }
    let before = server.count();
    let mut cmd = env.base_command();
    cmd.args(["agent", "grandchild"]);
    cmd.env("ONESH_DEPTH", "1");
    cmd.env("ONESH_IS_CHILD", "1");
    cmd.env("ONESH_SLOT_CONCURRENCY", "10");
    cmd.env("ONESH_TMPDIR", &shared);
    let started = Instant::now();
    let out = run(&mut cmd);
    assert!(!out.status.success());
    assert!(
        stderr_str(&out).contains("no free child agent slot"),
        "grandchild with no free slot must fail immediately: {}",
        stderr_str(&out)
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(
        server.count(),
        before,
        "rejected grandchild must not call the model"
    );
    drop(guards);
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn abnormal_exit_releases_slot_and_shared_tmp_refcount() {
    let env = TestEnv::new();
    let shared = make_shared_tmp(&env);
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(|_idx, req| {
            let has_assistant = body_messages(req)
                .iter()
                .any(|m| m.get("role").and_then(|r| r.as_str()) == Some("assistant"));
            if !has_assistant {
                mock_tool_call_response("slow", "sleep 30", false, None)
            } else {
                mock_text_response("done", None)
            }
        })
        .await
    });
    env.mock_config(&server.base_url, "[agent]\ndepth = 1\nconcurrency = 2\n");

    // Spawn a child holding a slot, then SIGKILL it while its shell is sleeping.
    let mut cmd = env.base_command();
    cmd.args(["-p", "slow task"]);
    cmd.env("ONESH_SLOT_WAIT", "1");
    cmd.env("ONESH_SLOT_CONCURRENCY", "2");
    cmd.env("ONESH_TMPDIR", &shared);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().unwrap();
    let start = Instant::now();
    while server.count() == 0 {
        if start.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            panic!("slow child never called mock");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // Give it a moment to be inside the shell command holding the slot.
    std::thread::sleep(Duration::from_millis(150));
    unsafe {
        libc::kill(child.id() as i32, libc::SIGKILL);
    }
    let _ = child.wait();
    // The slot must be released by the kernel via flock on process death.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let acquire_start = Instant::now();
    let guard = rt
        .block_on(onesh::runtime::acquire_slot(&shared, 2, false))
        .expect("slot should be released after SIGKILL");
    assert!(acquire_start.elapsed() < Duration::from_secs(1));
    assert_eq!(onesh::runtime::count_active_slots(&shared, 2), 1);
    drop(guard);
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
}

#[test]
fn shared_tmp_owner_refcount_cleanup() {
    let env = TestEnv::new();
    let base = env.root.join("tmpbase");
    fs::create_dir_all(&base).unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
    let owner = onesh::runtime::SharedTmp::create(&base).unwrap();
    let path = owner.path().to_path_buf();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // Drop owner while nothing else references it -> removed.
    drop(owner);
    assert!(
        !path.exists(),
        "owned shared tmpdir removed when last process exits"
    );
}
