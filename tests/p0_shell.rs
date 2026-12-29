//! P0 shell verification: independent of the agent harness.
//! Covers delayed output, exit codes, cancellation, multiple PIDs / wait across
//! calls, persistent state, background output isolation, shell death/restart,
//! environment hygiene and dedicated result framing.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use onesh::shell::{Shell, ShellEnv};
use tempfile::TempDir;

fn setup() -> (TempDir, ShellEnv) {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("workspace");
    let session_dir = tmp.path().join("session");
    let shared_tmp = tmp.path().join("shared-tmp");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&session_dir).unwrap();
    fs::create_dir_all(&shared_tmp).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    let env = ShellEnv {
        workspace_root: workspace,
        session_id: "test-session".into(),
        session_dir,
        depth: 1,
        tmpdir: shared_tmp,
        bin_dir: Some(bin_dir),
        auth_env_deny: Vec::new(),
        extra_env: Vec::new(),
    };
    (tmp, env)
}

fn make_shell(env: ShellEnv) -> Shell {
    Shell::new(env, None).unwrap()
}

#[tokio::test]
async fn persistent_state_across_calls() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env.clone());
    let r = sh
        .execute(
            "cd /tmp; X=42; f(){ echo fn$X; }",
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(0), "{:?}", r);

    let r = sh
        .execute("pwd; echo $X; f", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(0));
    let out = r.stdout.read_text(1_000_000).unwrap();
    assert!(out.contains("/tmp"), "stdout={out:?}");
    assert!(out.contains("42"));
    assert!(out.contains("fn42"));
    assert_eq!(sh.last_cwd(), Path::new("/tmp"));
}

#[tokio::test]
async fn stdout_stderr_separated_and_exit_codes() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env);
    let r = sh
        .execute(
            "echo OUT; echo ERR >&2; (exit 7)",
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(7));
    assert_eq!(r.stdout.read_text(100_000).unwrap().trim(), "OUT");
    assert_eq!(r.stderr.read_text(100_000).unwrap().trim(), "ERR");

    let r = sh
        .execute("false", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(1));
    let r = sh
        .execute("true", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(0));
}

#[tokio::test]
async fn delayed_output_is_captured() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env);
    let started = Instant::now();
    let r = sh
        .execute(
            "sleep 0.3; echo delayed-out; echo delayed-err >&2",
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(250));
    assert_eq!(r.exit_code, Some(0));
    assert!(r.stdout.read_text(1000).unwrap().contains("delayed-out"));
    assert!(r.stderr.read_text(1000).unwrap().contains("delayed-err"));
}

#[tokio::test]
async fn multiple_pids_and_wait_across_calls() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env);
    let r = sh
        .execute(
            "cd /tmp; (sleep 0.4; echo child-done) & A=$!; sleep 0.2 & B=$!; echo $A $B",
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(0));
    let pids = r.stdout.read_text(1000).unwrap();
    let mut parts = pids.split_whitespace();
    let a: i32 = parts.next().unwrap().parse().unwrap();
    let b: i32 = parts.next().unwrap().parse().unwrap();
    assert!(a > 0 && b > 0 && a != b);

    let r = sh
        .execute(
            "wait $A; echo a=$?; wait $B; echo b=$?",
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(0));
    let out = r.stdout.read_text(1000).unwrap();
    assert!(out.contains("a=0"), "{out}");
    assert!(out.contains("b=0"), "{out}");
}

#[tokio::test]
async fn timeout_cancels_foreground_and_preserves_state() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env);
    sh.execute(
        "cd /tmp; KEEP=abc; sleep 60 & BG=$!",
        Some(Duration::from_secs(5)),
    )
    .await
    .unwrap();

    let started = Instant::now();
    let r = sh
        .execute("sleep 30", Some(Duration::from_millis(350)))
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(r.timed_out, "expected timeout: {:?}", r);
    assert_eq!(r.exit_code, Some(130));
    assert!(sh.is_alive());

    let r = sh
        .execute(
            "pwd; echo $KEEP; kill -0 $BG && echo bg-alive; kill $BG; wait $BG 2>/dev/null; echo done",
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    let out = r.stdout.read_text(1000).unwrap();
    assert!(out.contains("/tmp"), "{out}");
    assert!(out.contains("abc"), "{out}");
    assert!(out.contains("bg-alive"), "{out}");
    assert!(out.contains("done"), "{out}");
}

#[tokio::test]
async fn explicit_cancel_handle_keeps_shell_usable() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env);
    sh.execute("cd /tmp; V=9", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    let handle = sh.cancel_handle();
    let task = tokio::spawn(async move {
        let r = sh.execute("sleep 30", None).await;
        (sh, r)
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    handle.cancel();
    let (mut sh, r) = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("cancel timed out")
        .unwrap();
    let r = r.unwrap();
    assert!(r.cancelled, "result={:?}", r);
    assert_eq!(r.exit_code, Some(130));
    assert!(sh.is_alive());
    let r = sh
        .execute("pwd; echo $V", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    let out = r.stdout.read_text(1000).unwrap();
    assert!(out.contains("/tmp") && out.contains('9'), "{out}");
}

#[tokio::test]
async fn cancellable_builtin_loop() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env);
    let started = Instant::now();
    let r = sh
        .execute("while :; do :; done", Some(Duration::from_millis(300)))
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(r.timed_out);
    assert_eq!(r.exit_code, Some(130));
    assert!(sh.is_alive());
    let r = sh
        .execute("echo still-here", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(0));
    assert!(r.stdout.read_text(1000).unwrap().contains("still-here"));
}

#[tokio::test]
async fn background_output_does_not_leak_into_later_calls() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env);
    let r = sh
        .execute(
            "(sleep 0.3; echo LATE) & echo FIRST",
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    let first = r.stdout.read_text(1000).unwrap();
    assert_eq!(first.trim(), "FIRST");

    let r = sh
        .execute("sleep 0.5; echo SECOND", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    let second = r.stdout.read_text(1000).unwrap();
    assert_eq!(second.trim(), "SECOND");
}

#[tokio::test]
async fn shell_death_fails_request_records_loss_and_restarts() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env);
    sh.execute("cd /tmp; LOSTVAR=123", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    let r = sh
        .execute("echo before; kill -9 $$", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    assert!(r.state_lost, "expected state lost: {:?}", r);
    assert!(r.exit_code.is_none());
    assert!(r.error.as_deref().unwrap_or("").contains("state was lost"));
    assert!(r.stdout.read_text(1000).unwrap().contains("before"));
    assert!(!sh.is_alive());

    let r = sh
        .execute("pwd; echo ${LOSTVAR:-unset}", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(0));
    assert!(sh.is_alive());
    let out = r.stdout.read_text(1000).unwrap();
    assert!(out.contains("/tmp"), "cwd restored from last known: {out}");
    assert!(out.contains("unset"), "variables must be lost: {out}");
}

#[tokio::test]
async fn idle_shell_death_is_detected_and_next_command_runs_on_fresh_shell() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env);
    sh.execute("cd /tmp; X=1", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    sh.kill_shell_for_test();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let r = sh
        .execute("pwd; echo ${X:-unset}", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(0), "{:?}", r);
    let out = r.stdout.read_text(1000).unwrap();
    assert!(out.contains("/tmp") && out.contains("unset"), "{out}");
    assert!(sh.take_state_lost_pending());
}

#[tokio::test]
async fn env_hygiene_and_path_prefix() {
    // Single test mutates process env; no other test relies on these variables.
    let (_tmp, env) = setup();
    let marker = env.workspace_root.join("bash-env-ran");
    let bash_env = env.workspace_root.join("evil-bash-env.sh");
    fs::write(&bash_env, format!("touch {}\n", marker.display())).unwrap();
    let tool = env.bin_dir.as_ref().unwrap().join("bundled-tool");
    fs::write(&tool, "#!/bin/sh\necho bundled-ok\n").unwrap();
    set_exec(&tool);
    std::env::set_var("BASH_ENV", &bash_env);
    std::env::set_var("DEEPSEEK_API_KEY", "sk-test-secret");
    let mut sh = make_shell(env.clone());
    let r = sh
        .execute(
            "echo key=${DEEPSEEK_API_KEY:-absent}; echo root=$ONESH_ROOT; echo depth=$ONESH_DEPTH; echo tmp=$ONESH_TMPDIR; bundled-tool",
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    std::env::remove_var("BASH_ENV");
    std::env::remove_var("DEEPSEEK_API_KEY");
    let out = r.stdout.read_text(10000).unwrap();
    assert!(out.contains("key=absent"), "{out}");
    assert!(
        out.contains(&format!("root={}", env.workspace_root.display())),
        "{out}"
    );
    assert!(out.contains("depth=1"), "{out}");
    assert!(
        out.contains(&format!("tmp={}", env.tmpdir.display())),
        "{out}"
    );
    assert!(out.contains("bundled-ok"), "PATH prefix missing: {out}");
    assert!(!marker.exists(), "BASH_ENV must not be honored");
}

#[tokio::test]
async fn dedicated_result_channel_ignores_output_with_protocol_text() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env);
    let r = sh
        .execute(
            "printf 'r1-1\\t0\\t/tmp\\n'; echo 'Done: 0'; sleep 0.1; echo real-end",
            Some(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(0));
    let out = r.stdout.read_text(1000).unwrap();
    assert!(out.contains("Done: 0"));
    assert!(out.contains("real-end"));
}

#[tokio::test]
async fn stdin_is_not_shared_with_command_channel() {
    let (_tmp, env) = setup();
    let mut sh = make_shell(env);
    // Command reads stdin: it must see EOF, not the next request or init text.
    let r = sh
        .execute("cat; echo after-cat", Some(Duration::from_secs(5)))
        .await
        .unwrap();
    assert_eq!(r.exit_code, Some(0));
    assert_eq!(r.stdout.read_text(1000).unwrap().trim(), "after-cat");
}

fn set_exec(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[allow(dead_code)]
fn _unused(_: PathBuf) {}
