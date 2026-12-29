//! Persistent Bash shell.
//!
//! One interactive Bash process (`bash --noprofile --norc`) runs per session attached
//! to a private pseudo-terminal. Interactive job control gives every external
//! foreground command its own process group, so cancellation can signal the
//! foreground job without killing the shell, while shell state (`cd`, variables,
//! functions, background jobs / `wait`) persists across calls.
//!
//! Protocol:
//! * command text is written to a per-request script file (never mixed with stdin);
//! * stdout/stderr of each request are redirected to separate files (captured in parallel);
//! * completion is reported on dedicated FD 4 as `request-id\tstatus\tcwd\n`;
//! * an empty prompt-driven `PROMPT_COMMAND` reports interrupted commands whose
//!   function was unwound by Bash, so cancellation still yields a result line;
//! * if the shell dies, EOF on the result pipe fails the request and later calls
//!   start a fresh shell (no automatic re-execution).

use anyhow::{anyhow, Context, Result};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::sync::Notify;

use crate::util::floor_char_boundary;

pub const RESULT_FD: i32 = 4;
static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub struct ShellEnv {
    pub workspace_root: PathBuf,
    pub session_id: String,
    pub session_dir: PathBuf,
    pub depth: u32,
    pub tmpdir: PathBuf,
    pub bin_dir: Option<PathBuf>,
    pub auth_env_deny: Vec<String>,
    /// Additional process-internal variables (e.g. child depth markers).
    pub extra_env: Vec<(String, String)>,
}

#[derive(Debug)]
pub struct OutputRef {
    pub path: PathBuf,
    pub bytes: u64,
}

impl OutputRef {
    pub fn read_all(&self, max_bytes: u64) -> Result<Vec<u8>> {
        let mut f = File::open(&self.path)
            .with_context(|| format!("opening captured output {}", self.path.display()))?;
        let mut buf = Vec::new();
        if self.bytes <= max_bytes {
            f.read_to_end(&mut buf)?;
        } else {
            let head_len = (max_bytes / 2) as usize;
            let mut head = vec![0u8; head_len];
            let n = f.read(&mut head)?;
            head.truncate(n);
            buf.extend_from_slice(&head);
            let marker = format!(
                "\n[... {} bytes omitted while reading {} ...]\n",
                self.bytes.saturating_sub(max_bytes),
                self.path.display()
            );
            buf.extend_from_slice(marker.as_bytes());
            let tail_len = max_bytes.saturating_sub(max_bytes / 2);
            if self.bytes > tail_len {
                f.seek(SeekFrom::End(-(tail_len as i64)))?;
                let mut tail = Vec::new();
                f.read_to_end(&mut tail)?;
                buf.extend_from_slice(&tail);
            }
        }
        Ok(buf)
    }

    pub fn read_text(&self, max_bytes: u64) -> Result<String> {
        let bytes = self.read_all(max_bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Move the captured file to a persistent artifact path.
    pub fn move_to(&self, dest: &Path) -> Result<u64> {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::rename(&self.path, dest).is_err() {
            fs::copy(&self.path, dest)?;
            let _ = fs::remove_file(&self.path);
        }
        Ok(self.bytes)
    }
}

#[derive(Debug)]
pub struct ShellResult {
    pub request_id: String,
    pub exit_code: Option<i32>,
    pub cwd: PathBuf,
    pub stdout: OutputRef,
    pub stderr: OutputRef,
    pub cancelled: bool,
    pub timed_out: bool,
    pub state_lost: bool,
    pub error: Option<String>,
    pub duration_ms: u128,
    pub command: String,
}

impl ShellResult {
    /// Remove per-request capture files after the caller has extracted what it needs.
    pub fn cleanup(&self) {
        let _ = fs::remove_file(&self.stdout.path);
        let _ = fs::remove_file(&self.stderr.path);
        if let Some(parent) = self.stdout.path.parent() {
            let _ = fs::remove_dir(parent);
        }
    }
}

impl Drop for ShellResult {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.stdout.path);
        let _ = fs::remove_file(&self.stderr.path);
    }
}

#[derive(Debug)]
enum ResultMsg {
    Done {
        id: String,
        status: i32,
        cwd: String,
    },
    Closed,
}

#[derive(Clone)]
pub struct CancelHandle {
    notify: Arc<Notify>,
}

impl CancelHandle {
    pub fn cancel(&self) {
        self.notify.notify_waiters();
    }
}

pub struct Shell {
    env: ShellEnv,
    child: Option<Child>,
    master: Option<OwnedFd>,
    result_rx: Option<mpsc::UnboundedReceiver<ResultMsg>>,
    result_thread: Option<std::thread::JoinHandle<()>>,
    drain_thread: Option<std::thread::JoinHandle<()>>,
    stop_threads: Arc<AtomicBool>,
    pty_log: Arc<Mutex<String>>,
    alive: bool,
    last_cwd: PathBuf,
    initial_cwd: PathBuf,
    generation: u64,
    shell_pid: Option<u32>,
    cancel_notify: Arc<Notify>,
    state_lost_pending: bool,
}

impl Shell {
    pub fn new(env: ShellEnv, initial_cwd: Option<&Path>) -> Result<Self> {
        let workspace_root = env.workspace_root.clone();
        let initial = initial_cwd
            .filter(|p| p.is_dir())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| workspace_root.clone());
        let mut shell = Self {
            env,
            child: None,
            master: None,
            result_rx: None,
            result_thread: None,
            drain_thread: None,
            stop_threads: Arc::new(AtomicBool::new(false)),
            pty_log: Arc::new(Mutex::new(String::new())),
            alive: false,
            last_cwd: initial.clone(),
            initial_cwd: initial,
            generation: 0,
            shell_pid: None,
            cancel_notify: Arc::new(Notify::new()),
            state_lost_pending: false,
        };
        shell.spawn()?;
        Ok(shell)
    }

    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            notify: self.cancel_notify.clone(),
        }
    }

    pub fn workspace_root(&self) -> &Path {
        &self.env.workspace_root
    }

    pub fn last_cwd(&self) -> &Path {
        &self.last_cwd
    }

    pub fn tmpdir(&self) -> &Path {
        &self.env.tmpdir
    }

    pub fn shell_pid(&self) -> Option<u32> {
        self.shell_pid
    }

    pub fn is_alive(&self) -> bool {
        self.alive
    }

    /// True if a previous request failed because the shell died and no new request
    /// has run since.
    pub fn take_state_lost_pending(&mut self) -> bool {
        let v = self.state_lost_pending;
        self.state_lost_pending = false;
        v
    }

    fn pty_log_tail(&self) -> String {
        let guard = self.pty_log.lock().unwrap();
        let s = guard.clone();
        let start = s.len().saturating_sub(512);
        let start = floor_char_boundary(&s, start);
        s[start..].escape_debug().to_string()
    }

    fn spawn(&mut self) -> Result<()> {
        self.cleanup_child();
        self.generation += 1;
        let gen = self.generation;
        let shell_work = self
            .env
            .session_dir
            .join("shell")
            .join(format!("gen-{gen}"));
        fs::create_dir_all(&shell_work)
            .with_context(|| format!("creating shell work dir {}", shell_work.display()))?;

        let master = open_pty_master()?;
        let slave_path = pty_slave_path(&master)?;
        let slave = open_pty_slave(&slave_path)?;
        configure_echo_off(slave.as_raw_fd())?;

        let (res_r, res_w) = make_pipe()?;
        let slave_raw = slave.as_raw_fd();
        let res_w_raw = res_w.as_raw_fd();

        let mut cmd = Command::new("bash");
        cmd.arg("--noprofile")
            .arg("--norc")
            .arg("--noediting")
            .arg("-i");
        cmd.current_dir(&self.env.workspace_root);
        cmd.env_clear();
        self.apply_env(&mut cmd);
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::ioctl(slave_raw, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                for target in [0, 1, 2] {
                    if libc::dup2(slave_raw, target) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                if libc::dup2(res_w_raw, RESULT_FD) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                for fd in 3..1024 {
                    if fd == RESULT_FD {
                        continue;
                    }
                    libc::close(fd);
                }
                Ok(())
            });
        }

        let child = cmd
            .spawn()
            .with_context(|| "spawning persistent bash shell")?;
        // Parent copies are no longer needed.
        drop(slave);
        drop(res_w);

        let pid = child.id();
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::unbounded_channel();
        let result_stop = stop.clone();
        let result_thread = std::thread::Builder::new()
            .name("onesh-shell-result".into())
            .spawn(move || {
                let res_r_fd = res_r.as_raw_fd();
                let mut file = File::from(res_r);
                let mut pending = Vec::<u8>::new();
                let mut buf = [0u8; 4096];
                loop {
                    if result_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    match poll_readable(res_r_fd, 50) {
                        Ok(0) => {
                            if result_stop.load(Ordering::SeqCst) {
                                break;
                            }
                            // Poll timed out; keep waiting.
                            continue;
                        }
                        Ok(_) => match file.read(&mut buf) {
                            Ok(0) => {
                                process_result_lines(&pending, &tx);
                                let _ = tx.send(ResultMsg::Closed);
                                break;
                            }
                            Ok(n) => {
                                pending.extend_from_slice(&buf[..n]);
                                drain_complete_lines(&mut pending, &tx);
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => {
                                process_result_lines(&pending, &tx);
                                let _ = tx.send(ResultMsg::Closed);
                                break;
                            }
                        },
                        Err(_) => {
                            if result_stop.load(Ordering::SeqCst) {
                                break;
                            }
                        }
                    }
                }
            })?;

        {
            let mut log = self.pty_log.lock().unwrap();
            log.clear();
        }
        let master_raw = master.as_raw_fd();
        let pty_log = self.pty_log.clone();
        let drain_stop = stop.clone();
        let drain_thread = std::thread::Builder::new()
            .name("onesh-shell-pty".into())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    if drain_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    match poll_readable(master_raw, 50) {
                        Ok(0) => continue,
                        Ok(_) => {
                            let n = unsafe {
                                libc::read(
                                    master_raw,
                                    buf.as_mut_ptr() as *mut libc::c_void,
                                    buf.len(),
                                )
                            };
                            if n <= 0 {
                                let err = std::io::Error::last_os_error();
                                if err.kind() == std::io::ErrorKind::Interrupted {
                                    continue;
                                }
                                if drain_stop.load(Ordering::SeqCst) {
                                    break;
                                }
                                if err.raw_os_error() == Some(libc::EIO) {
                                    break;
                                }
                                continue;
                            }
                            let chunk = String::from_utf8_lossy(&buf[..n as usize]).into_owned();
                            let mut log = pty_log.lock().unwrap();
                            log.push_str(&chunk);
                            let max = 16 * 1024;
                            if log.len() > max {
                                let cut = floor_char_boundary(&log, log.len() - max);
                                log.drain(..cut);
                            }
                        }
                        Err(_) => continue,
                    }
                }
            })?;

        self.child = Some(child);
        self.master = Some(master);
        self.result_rx = Some(rx);
        self.result_thread = Some(result_thread);
        self.drain_thread = Some(drain_thread);
        self.stop_threads = stop;
        self.shell_pid = Some(pid);
        self.alive = true;

        // Install wrapper function, prompt hook, and initial cd.
        let cd_target = if self.initial_cwd.is_dir() {
            self.initial_cwd.clone()
        } else {
            self.env.workspace_root.clone()
        };
        self.last_cwd = cd_target.clone();
        let init_cmd = format!(
            "{}; cd -- {} 2>/dev/null || cd -- {}; printf '__init\\t0\\t%s\\n' \"$PWD\" >&{}",
            shell_init_line(),
            shell_quote(&cd_target.to_string_lossy()),
            shell_quote(&self.env.workspace_root.to_string_lossy()),
            RESULT_FD
        );
        self.write_master(&(init_cmd + "\n"))?;

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if Instant::now() > deadline {
                self.cleanup_child();
                return Err(anyhow!(
                    "timed out waiting for persistent bash to initialize: {}",
                    self.pty_log_tail()
                ));
            }
            match self.result_rx.as_mut().map(|rx| rx.try_recv()) {
                Some(Ok(ResultMsg::Done { id, status, cwd })) => {
                    if id == "__init" {
                        if status != 0 {
                            self.cleanup_child();
                            return Err(anyhow!("bash init failed with status {status}"));
                        }
                        if !cwd.is_empty() {
                            self.last_cwd = PathBuf::from(cwd);
                        }
                        break;
                    }
                }
                Some(Ok(ResultMsg::Closed)) => {
                    self.alive = false;
                    let tail = self.pty_log_tail();
                    self.cleanup_child();
                    return Err(anyhow!(
                        "persistent bash exited during initialization: {tail}"
                    ));
                }
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    fn apply_env(&self, cmd: &mut Command) {
        let mut env: HashMap<std::ffi::OsString, std::ffi::OsString> =
            std::env::vars_os().collect();
        for key in ["BASH_ENV", "ENV", "CDPATH", "PROMPT_COMMAND"] {
            env.remove(std::ffi::OsStr::new(key));
        }
        let onesh_keys: Vec<_> = env
            .keys()
            .filter(|k| k.to_string_lossy().starts_with("ONESH_"))
            .cloned()
            .collect();
        for k in onesh_keys {
            env.remove(&k);
        }
        let mut deny: Vec<String> = vec![
            "DEEPSEEK_API_KEY".into(),
            "OPENAI_API_KEY".into(),
            "ANTHROPIC_API_KEY".into(),
            "GEMINI_API_KEY".into(),
            "GOOGLE_API_KEY".into(),
            "TAVILY_API_KEY".into(),
            "BRAVE_API_KEY".into(),
            "OPENROUTER_API_KEY".into(),
            "MISTRAL_API_KEY".into(),
            "GROQ_API_KEY".into(),
        ];
        deny.extend(self.env.auth_env_deny.iter().cloned());
        let extra: Vec<_> = env
            .keys()
            .filter(|k| {
                let s = k.to_string_lossy();
                s.ends_with("_API_KEY")
            })
            .cloned()
            .collect();
        for k in deny.into_iter().map(std::ffi::OsString::from).chain(extra) {
            env.remove(&k);
        }

        if let Some(bin_dir) = &self.env.bin_dir {
            let old_path = env
                .get(std::ffi::OsStr::new("PATH"))
                .cloned()
                .unwrap_or_default();
            let mut new_path = std::ffi::OsString::from(bin_dir.as_os_str());
            if !old_path.is_empty() {
                new_path.push(":");
                new_path.push(old_path);
            }
            env.insert("PATH".into(), new_path);
        }
        env.insert(
            "ONESH_ROOT".into(),
            self.env.workspace_root.as_os_str().to_os_string(),
        );
        env.insert(
            "ONESH_SESSION_ID".into(),
            self.env.session_id.clone().into(),
        );
        env.insert(
            "ONESH_SESSION_DIR".into(),
            self.env.session_dir.as_os_str().to_os_string(),
        );
        env.insert("ONESH_DEPTH".into(), self.env.depth.to_string().into());
        env.insert(
            "ONESH_TMPDIR".into(),
            self.env.tmpdir.as_os_str().to_os_string(),
        );
        for (k, v) in &self.env.extra_env {
            if k.starts_with("ONESH_") {
                env.insert(k.clone().into(), v.clone().into());
            }
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
    }

    fn write_master(&self, data: &str) -> Result<()> {
        let master = self
            .master
            .as_ref()
            .ok_or_else(|| anyhow!("shell PTY is not open"))?;
        let bytes = data.as_bytes();
        let mut written = 0;
        while written < bytes.len() {
            let n = unsafe {
                libc::write(
                    master.as_raw_fd(),
                    bytes[written..].as_ptr() as *const libc::c_void,
                    bytes.len() - written,
                )
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err).context("writing command to persistent bash");
            }
            written += n as usize;
        }
        Ok(())
    }

    fn stop_threads_and_join(&mut self) {
        self.stop_threads.store(true, Ordering::SeqCst);
        if let Some(t) = self.result_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.drain_thread.take() {
            let _ = t.join();
        }
        self.result_rx.take();
        self.master.take();
    }

    fn cleanup_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            let pid = child.id() as i32;
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            let _ = child.wait();
        }
        self.shell_pid = None;
        self.alive = false;
        self.stop_threads_and_join();
    }

    fn send_interrupt(&self) {
        let (Some(master), Some(shell_pid)) = (&self.master, self.shell_pid) else {
            return;
        };
        let fg = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
        let shell_pgid = unsafe { libc::getpgid(shell_pid as i32) };
        let target_pgid = if fg > 0 && fg != shell_pgid {
            fg
        } else {
            shell_pgid
        };
        if target_pgid > 0 {
            unsafe {
                libc::killpg(target_pgid, libc::SIGINT);
            }
        } else {
            unsafe {
                libc::kill(shell_pid as i32, libc::SIGINT);
            }
        }
    }

    fn kill_foreground_hard(&self) {
        let (Some(master), Some(shell_pid)) = (&self.master, self.shell_pid) else {
            return;
        };
        let fg = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
        let shell_pgid = unsafe { libc::getpgid(shell_pid as i32) };
        if fg > 0 && fg != shell_pgid {
            unsafe {
                libc::killpg(fg, libc::SIGKILL);
            }
        } else {
            unsafe {
                libc::kill(shell_pid as i32, libc::SIGKILL);
            }
        }
    }

    /// Execute one command in the persistent shell.
    pub async fn execute(
        &mut self,
        command: &str,
        timeout: Option<Duration>,
    ) -> Result<ShellResult> {
        // Detect a shell that died while idle; its state is lost, so recreate it
        // before running the new command (the new command was never sent to the
        // dead shell and is therefore safe to execute).
        let idle_dead = self
            .child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten())
            .is_some();
        if idle_dead {
            self.state_lost_pending = true;
            self.alive = false;
            self.cleanup_child();
        }
        if !self.alive || self.master.is_none() || self.result_rx.is_none() {
            self.spawn()?;
        }
        if command.contains('\0') {
            return Err(anyhow!("command contains NUL byte"));
        }
        let request_seq = REQUEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let request_id = format!("r{}-{}", std::process::id(), request_seq);
        let req_dir = self
            .env
            .session_dir
            .join("shell")
            .join(format!("gen-{}", self.generation))
            .join(&request_id);
        fs::create_dir_all(&req_dir)?;
        let script_path = req_dir.join("command.sh");
        let out_path = req_dir.join("stdout");
        let err_path = req_dir.join("stderr");
        fs::write(&script_path, command.as_bytes())?;
        File::create(&out_path)?;
        File::create(&err_path)?;

        let started = Instant::now();
        let line = format!(
            "__onesh_exec {} {} {} {}\n",
            shell_quote(&request_id),
            shell_quote(&script_path.to_string_lossy()),
            shell_quote(&out_path.to_string_lossy()),
            shell_quote(&err_path.to_string_lossy())
        );
        if let Err(e) = self.write_master(&line) {
            // The shell died before receiving the command; report failure and
            // leave a fresh shell for the next call.
            self.alive = false;
            self.state_lost_pending = true;
            let _ = self.cleanup_dead_after_write_failure();
            let stdout = file_ref(out_path)?;
            let stderr = file_ref(err_path)?;
            let _ = fs::remove_file(&script_path);
            return Ok(ShellResult {
                request_id,
                exit_code: None,
                cwd: self.last_cwd.clone(),
                stdout,
                stderr,
                cancelled: false,
                timed_out: false,
                state_lost: true,
                error: Some(format!(
                    "persistent bash was unavailable when the request was submitted: {e}"
                )),
                duration_ms: started.elapsed().as_millis(),
                command: command.to_string(),
            });
        }

        let mut rx = self.result_rx.take().expect("result channel present");
        let notify = self.cancel_notify.clone();
        let notified = notify.notified();
        tokio::pin!(notified);

        enum WaitOutcome {
            Done(i32, String),
            Closed,
        }

        let deadline = timeout.map(|d| tokio::time::Instant::now() + d);
        let mut cancelled = false;
        let mut timed_out = false;
        let mut cancel_started: Option<tokio::time::Instant> = None;
        let mut hard_killed = false;

        let outcome = loop {
            match rx.try_recv() {
                Ok(ResultMsg::Done { id, status, cwd }) if id == request_id => {
                    break WaitOutcome::Done(status, cwd);
                }
                Ok(ResultMsg::Done { .. }) => continue,
                Ok(ResultMsg::Closed) => break WaitOutcome::Closed,
                Err(mpsc::error::TryRecvError::Empty) => {}
                Err(mpsc::error::TryRecvError::Disconnected) => break WaitOutcome::Closed,
            }
            if hard_killed {
                match tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
                    Ok(Some(ResultMsg::Done { id, status, cwd })) if id == request_id => {
                        break WaitOutcome::Done(status, cwd);
                    }
                    Ok(Some(ResultMsg::Done { .. })) => continue,
                    _ => break WaitOutcome::Closed,
                }
            }
            if let Some(cancel_t) = cancel_started {
                if cancel_t.elapsed() > Duration::from_secs(2) {
                    self.kill_foreground_hard();
                    hard_killed = true;
                    continue;
                }
            }
            let hard_deadline = cancel_started.map(|t| t + Duration::from_secs(2));
            tokio::select! {
                biased;
                msg = rx.recv() => {
                    match msg {
                        Some(ResultMsg::Done { id, status, cwd }) if id == request_id => {
                            break WaitOutcome::Done(status, cwd);
                        }
                        Some(ResultMsg::Done { .. }) => continue,
                        Some(ResultMsg::Closed) | None => break WaitOutcome::Closed,
                    }
                }
                _ = &mut notified, if !cancelled && !timed_out => {
                    cancelled = true;
                    self.send_interrupt();
                    cancel_started = Some(tokio::time::Instant::now());
                }
                _ = sleep_until_opt(deadline), if deadline.is_some() && !cancelled && !timed_out => {
                    timed_out = true;
                    self.send_interrupt();
                    cancel_started = Some(tokio::time::Instant::now());
                }
                _ = sleep_until_opt(hard_deadline), if hard_deadline.is_some() && !hard_killed => {
                    self.kill_foreground_hard();
                    hard_killed = true;
                }
            }
        };

        let duration_ms = started.elapsed().as_millis();
        self.result_rx = Some(rx);

        match outcome {
            WaitOutcome::Done(status, cwd) => {
                let cwd_path = if cwd.is_empty() {
                    self.last_cwd.clone()
                } else {
                    PathBuf::from(cwd)
                };
                if cwd_path.is_dir() {
                    self.last_cwd = cwd_path;
                }
                let stdout = file_ref(out_path)?;
                let stderr = file_ref(err_path)?;
                let _ = fs::remove_file(&script_path);
                Ok(ShellResult {
                    request_id,
                    exit_code: Some(status),
                    cwd: self.last_cwd.clone(),
                    stdout,
                    stderr,
                    cancelled,
                    timed_out,
                    state_lost: false,
                    error: None,
                    duration_ms,
                    command: command.to_string(),
                })
            }
            WaitOutcome::Closed => {
                let exit = self
                    .child
                    .as_mut()
                    .and_then(|c| c.try_wait().ok().flatten())
                    .and_then(|s| s.code());
                self.alive = false;
                self.state_lost_pending = true;
                if let Some(mut child) = self.child.take() {
                    let _ = child.wait();
                }
                self.shell_pid = None;
                self.stop_threads_and_join();
                let stdout = file_ref(out_path)?;
                let stderr = file_ref(err_path)?;
                let _ = fs::remove_file(&script_path);
                Ok(ShellResult {
                    request_id,
                    exit_code: None,
                    cwd: self.last_cwd.clone(),
                    stdout,
                    stderr,
                    cancelled,
                    timed_out,
                    state_lost: true,
                    error: Some(format!(
                        "persistent bash exited while running command (status={:?}); shell state was lost and will be recreated on the next call",
                        exit
                    )),
                    duration_ms,
                    command: command.to_string(),
                })
            }
        }
    }

    fn cleanup_dead_after_write_failure(&mut self) -> Result<()> {
        if let Some(mut child) = self.child.take() {
            let _ = child.wait();
        }
        self.shell_pid = None;
        self.stop_threads_and_join();
        Ok(())
    }

    /// Force the shell process to die (used by tests to exercise death handling).
    pub fn kill_shell_for_test(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let pid = child.id() as i32;
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.cleanup_child();
    }
}

async fn sleep_until_opt(at: Option<tokio::time::Instant>) {
    match at {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending::<()>().await,
    }
}

/// Poll with a timeout. Returns Ok(0) on timeout, Ok(1) when readable, Err on error.
fn poll_readable(fd: RawFd, timeout_ms: i32) -> std::io::Result<i32> {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            return Ok(0);
        }
        return Err(err);
    }
    if rc == 0 {
        Ok(0)
    } else {
        Ok(1)
    }
}

fn process_result_lines(pending: &[u8], tx: &mpsc::UnboundedSender<ResultMsg>) {
    let text = String::from_utf8_lossy(pending);
    for line in text.lines() {
        parse_and_send(line, tx);
    }
}

fn drain_complete_lines(pending: &mut Vec<u8>, tx: &mpsc::UnboundedSender<ResultMsg>) {
    while let Some(pos) = pending.iter().position(|b| *b == b'\n') {
        let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
        let line = String::from_utf8_lossy(&line_bytes);
        parse_and_send(line.trim_end_matches(['\r', '\n']), tx);
    }
}

fn parse_and_send(line: &str, tx: &mpsc::UnboundedSender<ResultMsg>) {
    let mut parts = line.splitn(3, '\t');
    let id = parts.next().unwrap_or("");
    let status = parts.next().and_then(|s| s.parse::<i32>().ok());
    let cwd = parts.next().unwrap_or("");
    if let Some(status) = status {
        let _ = tx.send(ResultMsg::Done {
            id: id.to_string(),
            status,
            cwd: cwd.to_string(),
        });
    }
}

fn file_ref(path: PathBuf) -> Result<OutputRef> {
    let md = fs::metadata(&path)?;
    Ok(OutputRef {
        bytes: md.len(),
        path,
    })
}

fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn shell_init_line() -> String {
    let parts = [
        "PS1=''",
        "PS2=''",
        "set +o history",
        "__onesh_current_id=''",
        concat!(
            "__onesh_exec(){ local id=$1; __onesh_current_id=$id; ",
            "eval \"$(<\"$2\")\" >\"$3\" 2>\"$4\" </dev/null 4>&-; local rc=$?; ",
            "__onesh_current_id=''; ",
            "printf '%s\\t%s\\t%s\\n' \"$id\" \"$rc\" \"$PWD\" >&4; }"
        ),
        concat!(
            "__onesh_prompt(){ local rc=$?; ",
            "if [ -n \"$__onesh_current_id\" ]; then ",
            "local id=$__onesh_current_id; __onesh_current_id=''; ",
            "printf '%s\\t%s\\t%s\\n' \"$id\" \"$rc\" \"$PWD\" >&4; fi; ",
            "return $rc; }"
        ),
        "PROMPT_COMMAND=__onesh_prompt",
    ];
    parts.join("; ")
}

fn make_pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error()).context("creating pipe");
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn open_pty_master() -> Result<OwnedFd> {
    let fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("posix_openpt");
    }
    if unsafe { libc::grantpt(fd) } != 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e).context("grantpt");
    }
    if unsafe { libc::unlockpt(fd) } != 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e).context("unlockpt");
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn pty_slave_path(master: &OwnedFd) -> Result<PathBuf> {
    let mut buf = [0i8; 256];
    let rc = unsafe { libc::ptsname_r(master.as_raw_fd(), buf.as_mut_ptr(), buf.len()) };
    if rc != 0 {
        return Err(std::io::Error::from_raw_os_error(rc)).context("ptsname_r");
    }
    let cstr = unsafe { CStr::from_ptr(buf.as_ptr()) };
    Ok(PathBuf::from(cstr.to_string_lossy().into_owned()))
}

fn open_pty_slave(path: &Path) -> Result<OwnedFd> {
    let c = CString::new(path.to_string_lossy().as_bytes())?;
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("opening pty slave");
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn configure_echo_off(fd: RawFd) -> Result<()> {
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut termios) } != 0 {
        return Err(std::io::Error::last_os_error()).context("tcgetattr");
    }
    termios.c_lflag &= !(libc::ECHO | libc::ECHONL);
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &termios) } != 0 {
        return Err(std::io::Error::last_os_error()).context("tcsetattr");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::shell_quote;

    #[test]
    fn quotes_single_quotes() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }
}
