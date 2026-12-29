//! P2 distribution, instructions, JSONL history/recovery/resume tests.

mod common;

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use common::*;
use serde_json::Value;
use tempfile::TempDir;

fn temp_paths(root: &std::path::Path) -> onesh::paths::XdgPaths {
    onesh::paths::XdgPaths {
        config: root.join("cfg/onesh"),
        data: root.join("data/onesh"),
        state: root.join("state/onesh"),
        cache: root.join("cache/onesh"),
    }
}

#[test]
fn bundle_offline_extraction_lock_atomic_and_old_version_retention() {
    let tmp = TempDir::new().unwrap();
    let paths = temp_paths(tmp.path());
    let install = onesh::bundle::ensure_bundle(&paths).unwrap();
    assert!(install.extracted);
    let bin = install.bin_dir.clone();
    for name in [
        "rg",
        "fd",
        "jq",
        "ast-grep",
        "sd",
        "agent",
        "instructions",
        "search",
        "onesh",
    ] {
        let p = bin.join(name);
        assert!(p.is_file(), "missing bundled {}", p.display());
        let mode = fs::metadata(&p).unwrap().permissions().mode();
        assert!(mode & 0o111 != 0, "{name} must be executable");
    }
    assert!(!bin.join("sg").exists(), "sg alias must not be created");
    // Bundle directory is user-private; complete marker exists.
    assert_eq!(
        fs::metadata(&install.bundle_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(install.bundle_dir.join(".complete").is_file());
    assert!(onesh::bundle::embedded_manifest().len() >= 5);

    // Run bundled tools with a PATH containing ONLY the bundle bin dir.
    let run_tool = |name: &str, args: &[&str], stdin: Option<&str>| -> std::process::Output {
        let mut c = Command::new(bin.join(name));
        c.args(args)
            .env_clear()
            .env("PATH", format!("{}", bin.display()))
            .env("HOME", tmp.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = c.spawn().unwrap();
        if let Some(input) = stdin {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    };
    let out = run_tool("rg", &["--version"], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("ripgrep"));
    let out = run_tool("fd", &["--version"], None);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("fd "));
    let out = run_tool("jq", &["-c", "."], Some("{\"a\":1}\n"));
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{\"a\":1}");
    let out = run_tool("sd", &["foo", "bar"], Some("foo baz\n"));
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "bar baz");
    let out = run_tool("ast-grep", &["--version"], None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("ast-grep"));

    // Functional search using only bundled bin in PATH.
    let search_dir = tmp.path().join("searchdir");
    fs::create_dir_all(&search_dir).unwrap();
    fs::write(search_dir.join("a.txt"), "needle-123\n").unwrap();
    let out = run_tool(
        "rg",
        &["-n", "needle-123", search_dir.to_str().unwrap()],
        None,
    );
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("needle-123"));

    // Re-running is fast/no-op and leaves old version directories untouched.
    let old_dir = paths.bundles_dir().join("onesh-old-version");
    fs::create_dir_all(old_dir.join("bin")).unwrap();
    fs::write(old_dir.join("bin/rg"), "old").unwrap();
    let again = onesh::bundle::ensure_bundle(&paths).unwrap();
    assert!(!again.extracted);
    assert_eq!(again.bin_dir, install.bin_dir);
    assert!(
        old_dir.join("bin/rg").is_file(),
        "old bundle dir must remain for running sessions"
    );

    // Concurrent first-run extractions are serialized by the lock.
    let tmp2 = TempDir::new().unwrap();
    let paths2 = std::sync::Arc::new(temp_paths(tmp2.path()));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let p = paths2.clone();
        handles.push(std::thread::spawn(move || {
            onesh::bundle::ensure_bundle(&p).unwrap()
        }));
    }
    let mut extracted_count = 0;
    let mut dirs = HashSet::new();
    for h in handles {
        let r = h.join().unwrap();
        dirs.insert(r.bin_dir.clone());
        if r.extracted {
            extracted_count += 1;
        }
        assert!(r.bin_dir.join("rg").is_file());
    }
    assert_eq!(dirs.len(), 1);
    assert_eq!(extracted_count, 1, "lock must serialize extraction");
    let leftovers: Vec<_> = fs::read_dir(paths2.bundles_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "no temp dirs should remain");
}

#[test]
fn instructions_scope_order_dedup_and_new_file_parent() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("repo");
    fs::create_dir_all(ws.join(".git")).unwrap();
    fs::create_dir_all(ws.join("src/a")).unwrap();
    fs::create_dir_all(ws.join("src/other")).unwrap();
    fs::create_dir_all(ws.join("other")).unwrap();
    // Parent outside project root must never be read.
    fs::write(tmp.path().join("AGENTS.md"), "PARENT SECRET").unwrap();
    fs::write(ws.join("AGENTS.md"), "ROOT RULES\n").unwrap();
    fs::write(ws.join("src/other/AGENTS.md"), "OTHER RULES\n").unwrap();
    fs::write(ws.join("src/AGENTS.md"), "SRC RULES\n").unwrap();
    fs::write(ws.join("src/a/AGENTS.md"), "A RULES\n").unwrap();
    fs::write(ws.join("src/a/deep.txt"), "x").unwrap();
    fs::write(ws.join("src/other/x.txt"), "x").unwrap();

    let run_instr = |args: &[&str], cwd: &std::path::Path| -> (i32, String, String) {
        let out = Command::new(onesh_bin())
            .arg("instructions")
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", tmp.path())
            .current_dir(cwd)
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    let (code, out, err) = run_instr(&["src/a/deep.txt"], &ws);
    assert_eq!(code, 0, "{err}");
    assert!(!out.contains("PARENT SECRET"));
    assert!(!out.contains("OTHER RULES"));
    let root_pos = out.find("ROOT RULES").unwrap();
    let src_pos = out.find("SRC RULES").unwrap();
    let a_pos = out.find("A RULES").unwrap();
    assert!(root_pos < src_pos && src_pos < a_pos, "{out}");
    assert!(out.contains(&format!("# AGENTS.md ({})", ws.join("AGENTS.md").display())));
    assert!(out.contains(&format!(
        "# AGENTS.md ({})",
        ws.join("src/a/AGENTS.md").display()
    )));

    // New file resolves through nearest existing parent (src).
    let (code, out2, _) = run_instr(&["src/newfile.rs"], &ws);
    assert_eq!(code, 0);
    assert!(out2.contains("ROOT RULES") && out2.contains("SRC RULES"));
    assert!(!out2.contains("A RULES"));

    // Two paths: common instructions emitted once, source-labeled.
    let (code, out3, _) = run_instr(&["src/a/deep.txt", "src/other/x.txt"], &ws);
    assert_eq!(code, 0);
    assert_eq!(out3.matches("ROOT RULES").count(), 1, "{out3}");
    assert_eq!(out3.matches("SRC RULES").count(), 1, "{out3}");
    assert_eq!(out3.matches("A RULES").count(), 1, "{out3}");
    assert_eq!(out3.matches("OTHER RULES").count(), 1, "{out3}");

    // Directory target includes that directory's AGENTS.md.
    let (code, out4, _) = run_instr(&["src"], &ws);
    assert_eq!(code, 0);
    assert!(out4.contains("ROOT RULES") && out4.contains("SRC RULES"));
    assert!(!out4.contains("A RULES"));

    // Non-git workspace root is the upper bound, not ancestors outside it.
    let ws2 = tmp.path().join("nogit");
    fs::create_dir_all(ws2.join("sub")).unwrap();
    fs::write(ws2.join("AGENTS.md"), "NOGIT ROOT\n").unwrap();
    fs::write(ws2.join("sub/AGENTS.md"), "NOGIT SUB\n").unwrap();
    fs::write(ws2.join("sub/f.txt"), "x").unwrap();
    let out = Command::new(onesh_bin())
        .arg("instructions")
        .arg("sub/f.txt")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", tmp.path())
        .env("ONESH_ROOT", &ws2)
        .current_dir(&ws2)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.contains("NOGIT ROOT") && out.contains("NOGIT SUB"),
        "{out}"
    );
    assert!(!out.contains("PARENT SECRET"));

    // Target outside any git/workspace root: only its own directory's file.
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("AGENTS.md"), "OUTSIDE ROOT\n").unwrap();
    fs::write(outside.join("f.rs"), "x").unwrap();
    let (code, out5, _) = run_instr(&[outside.join("f.rs").to_str().unwrap()], &ws);
    assert_eq!(code, 0);
    assert!(out5.contains("OUTSIDE ROOT"));
    assert!(!out5.contains("PARENT SECRET"));
    assert!(!out5.contains("ROOT RULES"));
}

#[test]
fn resume_listing_recovery_cwd_restore_and_all() {
    let env = TestEnv::new();
    // Session 1 in workspace ws.
    let main_count = Arc::new(AtomicUsize::new(0));
    let mc = main_count.clone();
    let server = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc.fetch_add(1, Ordering::SeqCst);
                match n {
                    0 => mock_tool_call_response(
                        "c1",
                        "mkdir -p sub && cd sub && echo hello > file.txt && echo persisted",
                        false,
                        None,
                    ),
                    _ => mock_text_response("first done", None),
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server.base_url, "");
    let mut cmd = env.base_command();
    cmd.args(["-p", "remember this"]);
    let out = run(&mut cmd);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    assert_eq!(stdout_str(&out).trim(), "first done");
    let sessions = env.session_files();
    assert_eq!(sessions.len(), 1);
    let session_file = sessions[0].clone();
    let session_id = session_file
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let mode = fs::metadata(&session_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "session file must be owner-only");

    // Second workspace with its own session.
    let ws2 = env.root.join("ws2");
    fs::create_dir_all(&ws2).unwrap();
    let mc2 = Arc::new(AtomicUsize::new(0));
    let server2 = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, _req| {
            mc2.fetch_add(1, Ordering::SeqCst);
            mock_text_response("ws2 done", None)
        })
        .await
    });
    env.mock_config(&server2.base_url, "");
    let mut cmd2 = env.base_command();
    cmd2.current_dir(&ws2).args(["-p", "second workspace"]);
    let out2 = run(&mut cmd2);
    assert!(out2.status.success(), "stderr={}", stderr_str(&out2));
    let sessions2 = env.session_files();
    assert_eq!(sessions2.len(), 2);
    let other_id = sessions2
        .iter()
        .find(|p| **p != session_file)
        .unwrap()
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // --resume lists current workspace only; --resume --all lists both.
    let mut list = env.base_command();
    list.arg("--resume");
    let out = run(&mut list);
    assert!(out.status.success(), "stderr={}", stderr_str(&out));
    let ls = stdout_str(&out);
    assert!(ls.contains(&session_id), "{ls}");
    assert!(!ls.contains(&other_id), "{ls}");
    assert!(ls.contains("remember this"), "{ls}");

    let mut list_all = env.base_command();
    list_all.args(["--resume", "--all"]);
    let out = run(&mut list_all);
    assert!(out.status.success());
    let ls_all = stdout_str(&out);
    assert!(
        ls_all.contains(&session_id) && ls_all.contains(&other_id),
        "{ls_all}"
    );

    // Corrupt trailing record, then resume in a new process with prompt.
    {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&session_file)
            .unwrap();
        f.write_all(b"{\"seq\":999,\"session_id\":\"broken")
            .unwrap();
    }
    let main_count3 = Arc::new(AtomicUsize::new(0));
    let mc3 = main_count3.clone();
    let seen_first_request = Arc::new(std::sync::Mutex::new(None::<Value>));
    let seen_clone = seen_first_request.clone();
    let server3 = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| {
            if classify_request(req) != RequestKind::Main {
                return mock_text_response("unexpected", None);
            }
            let n = mc3.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                *seen_clone.lock().unwrap() = req.body_json.clone();
                mock_tool_call_response("r1", "pwd; echo resumed-output", false, None)
            } else {
                mock_text_response("second done", None)
            }
        })
        .await
    });
    // Config file is shared; base command uses same config with base_url updated.
    env.mock_config(&server3.base_url, "");
    let mut resume_cmd = env.base_command();
    resume_cmd.args(["--resume", &session_id, "-p", "second prompt"]);
    let out = run(&mut resume_cmd);
    let stderr = stderr_str(&out);
    assert!(out.status.success(), "stderr={stderr}");
    assert_eq!(stdout_str(&out).trim(), "second done");
    assert!(stderr.contains("recovered session"), "stderr={stderr}");
    // The resumed request must contain the full previous conversation.
    let first_req = seen_first_request.lock().unwrap().clone().unwrap();
    let msgs = first_req["messages"].as_array().unwrap();
    let texts: Vec<String> = msgs
        .iter()
        .filter_map(|m| m["content"].as_str().map(|s| s.to_string()))
        .collect();
    assert!(texts.iter().any(|t| t == "remember this"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "first done"), "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("persisted")), "{texts:?}");
    assert!(texts.iter().any(|t| t == "second prompt"), "{texts:?}");
    // All JSONL lines valid after repair; events appended; seq monotonic.
    let text = fs::read_to_string(&session_file).unwrap();
    let events: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("every line valid after repair"))
        .collect();
    let mut prev_seq = 0u64;
    for e in &events {
        let seq = e["seq"].as_u64().unwrap();
        assert!(seq > prev_seq, "seq must be monotonic");
        prev_seq = seq;
    }
    assert!(events.iter().any(|e| e["kind"] == "resume"));
    let tool_after_resume = events
        .iter()
        .rev()
        .find(|e| e["kind"] == "tool_result" && e["tool_call_id"] == "r1")
        .unwrap();
    assert_eq!(
        tool_after_resume["cwd"].as_str().unwrap(),
        env.workspace.join("sub").to_string_lossy(),
        "shell CWD should be restored to ws/sub"
    );

    // Delete the saved CWD: resume must fall back to workspace root with notice.
    fs::remove_dir_all(env.workspace.join("sub")).unwrap();
    let main_count4 = Arc::new(AtomicUsize::new(0));
    let mc4 = main_count4.clone();
    let server4 = tokio::runtime::Runtime::new().unwrap().block_on(async {
        MockServer::start(move |_idx, req| match classify_request(req) {
            RequestKind::Main => {
                let n = mc4.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    mock_tool_call_response("r2", "pwd", false, None)
                } else {
                    mock_text_response("third done", None)
                }
            }
            _ => mock_text_response("unexpected", None),
        })
        .await
    });
    env.mock_config(&server4.base_url, "");
    let mut resume_cmd = env.base_command();
    resume_cmd.args(["--resume", &session_id, "-p", "third prompt"]);
    let out = run(&mut resume_cmd);
    let stderr = stderr_str(&out);
    assert!(out.status.success(), "stderr={stderr}");
    assert!(
        stderr.contains("no longer exists; reset to workspace root"),
        "stderr={stderr}"
    );
    let text = fs::read_to_string(&session_file).unwrap();
    let events: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let tool_r2 = events
        .iter()
        .rev()
        .find(|e| e["kind"] == "tool_result" && e["tool_call_id"] == "r2")
        .unwrap();
    assert_eq!(
        tool_r2["cwd"].as_str().unwrap(),
        env.workspace.to_string_lossy()
    );
    assert!(events.iter().any(|e| e["kind"] == "notice"
        && e["text"]
            .as_str()
            .unwrap_or("")
            .contains("no longer exists")));

    // Both CWD and workspace root missing, non-TTY: error asks for destination.
    fs::remove_dir_all(&env.workspace).unwrap();
    let mut resume_cmd = env.base_command();
    resume_cmd.current_dir(&env.root);
    resume_cmd.args(["--resume", &session_id, "-p", "fourth"]);
    let out = run(&mut resume_cmd);
    assert!(!out.status.success());
    assert!(
        stderr_str(&out).contains("both last shell CWD and workspace root")
            && stderr_str(&out).contains("-C"),
        "stderr={}",
        stderr_str(&out)
    );

    // Unknown session id fails cleanly.
    let mut bad = env.base_command();
    bad.current_dir(&env.root);
    bad.args(["--resume", "does-not-exist", "-p", "x"]);
    let out = run(&mut bad);
    assert!(!out.status.success());
    assert!(stderr_str(&out).contains("not found"));
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server.stop());
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server2.stop());
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server3.stop());
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(server4.stop());
}
