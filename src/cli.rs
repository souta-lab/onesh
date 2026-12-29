use anyhow::{anyhow, Context, Result};
use serde_json::json;
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::agent_loop::{Agent, AgentInit, ProgressEvent};
use crate::bundle;
use crate::config::Config;
use crate::goal::{self, GoalSpec};
use crate::paths::XdgPaths;
use crate::runtime::{self, SharedTmp, SlotGuard};
use crate::session::{self, LogEvent, SessionLog};
use crate::util::{canonical_or_normalized, ensure_dir_mode, normalize_abs};

const HELP: &str = "\
OneSH v0.1 — coding agent with a persistent Bash shell

Usage:
  onesh                         Start the interactive inline TUI (TTY only)
  onesh [OPTIONS] [PROMPT...]
  onesh -p <PROMPT>
  onesh --goal <GOAL.md> [--check <CMD>] [--judge <MODEL|inherit>]
  onesh --resume [SESSION_ID] [--all]
  onesh agent [OPTIONS] <prompt...>
  onesh instructions <path>...
  onesh search <query...>

Options:
  -p, --prompt <TEXT>    Batch prompt (final answer to stdout, progress to stderr)
  -C, --cwd <DIR>        Workspace root (relative to invocation CWD; must exist)
      --model <MODEL>    Model reference, e.g. opencode-go/deepseek-v4.1-flash
      --config <FILE>    Config file (default: $XDG_CONFIG_HOME/onesh/config.toml)
      --goal <FILE>      Goal file; injected once as the initial request
      --check <CMD>      Verification command (exit 0 required before Judge)
      --judge <MODEL>    Judge model (default: inherit; omitted with --check-only)
      --resume [ID]      List sessions for this workspace, or resume ID/prefix
      --all              With --resume: list/search all workspaces
      --json             Print a single JSON result object (implies batch)
      --verbose          Batch: show tool output previews; --version: bundle details
      --ephemeral        Do not persist session history (used by child agents)
      --licenses         Print bundled third-party component summary
      -h, --help         Show this help
  -V, --version          Show version

Environment:
  OPENCODE_API_KEY       Credential for the default OpenCode Go provider
  ONESH_MODEL            Default model override (same format as --model)
  ONESH_CONFIG           Config file path override

TUI slash commands: /help /model /stats /goal /resume /new /compact /config /quit

Fixed behavior: only the `bash` tool is exposed; execution is YOLO with the
invoking user's OS permissions. Use a dedicated user or container for isolation.";

#[derive(Debug, Default)]
struct Options {
    prompt: Option<String>,
    positional: Vec<String>,
    cwd: Option<String>,
    model: Option<String>,
    config_path: Option<String>,
    goal: Option<String>,
    check: Option<String>,
    judge: Option<String>,
    resume_present: bool,
    resume_id: Option<String>,
    all: bool,
    json: bool,
    verbose: bool,
    ephemeral: bool,
    help: bool,
    version: bool,
    licenses: bool,
}

fn parse_args(args: &[String]) -> Result<Options> {
    let mut o = Options::default();
    let mut i = 0usize;
    let mut positional_only = false;
    while i < args.len() {
        let a = &args[i];
        if positional_only {
            o.positional.push(a.clone());
            i += 1;
            continue;
        }
        match a.as_str() {
            "--" => positional_only = true,
            "-h" | "--help" => o.help = true,
            "-V" | "--version" => o.version = true,
            "--licenses" => o.licenses = true,
            "-p" | "--prompt" | "--print" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| anyhow!("{a} requires a text argument"))?;
                if o.prompt.is_some() {
                    return Err(anyhow!("prompt specified more than once"));
                }
                o.prompt = Some(v.clone());
            }
            "-C" | "--cwd" => {
                i += 1;
                o.cwd = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow!("{a} requires a directory argument"))?
                        .clone(),
                );
            }
            "--model" => {
                i += 1;
                o.model = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow!("--model requires an argument"))?
                        .clone(),
                );
            }
            "--config" => {
                i += 1;
                o.config_path = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow!("--config requires a path"))?
                        .clone(),
                );
            }
            "--goal" => {
                i += 1;
                o.goal = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow!("--goal requires a path"))?
                        .clone(),
                );
            }
            "--check" => {
                i += 1;
                o.check = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow!("--check requires a command"))?
                        .clone(),
                );
            }
            "--judge" => {
                i += 1;
                o.judge = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow!("--judge requires a model or 'inherit'"))?
                        .clone(),
                );
            }
            "--resume" => {
                o.resume_present = true;
                if let Some(next) = args.get(i + 1) {
                    if !next.starts_with('-') {
                        o.resume_id = Some(next.clone());
                        i += 1;
                    }
                }
            }
            "--all" => o.all = true,
            "--json" => o.json = true,
            "--verbose" => o.verbose = true,
            "--ephemeral" => o.ephemeral = true,
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(anyhow!("unknown option '{other}' (see onesh --help)"));
            }
            _ => o.positional.push(a.clone()),
        }
        i += 1;
    }
    if o.prompt.is_some() && !o.positional.is_empty() {
        return Err(anyhow!(
            "cannot combine -p/--prompt with a positional prompt"
        ));
    }
    if o.prompt.is_none() && !o.positional.is_empty() {
        o.prompt = Some(o.positional.join(" "));
    }
    Ok(o)
}

fn resolve_cwd_arg(invocation_cwd: &Path, dir: &str) -> Result<PathBuf> {
    let p = PathBuf::from(dir);
    let joined = if p.is_absolute() {
        p
    } else {
        invocation_cwd.join(p)
    };
    let canon = fs::canonicalize(&joined).map_err(|e| {
        anyhow!(
            "cannot resolve working directory '{}': {e}",
            joined.display()
        )
    })?;
    if !canon.is_dir() {
        return Err(anyhow!(
            "working directory '{}' is not a directory",
            canon.display()
        ));
    }
    Ok(canon)
}

fn last_model_from_events(events: &[LogEvent]) -> Option<String> {
    for ev in events.iter().rev() {
        match ev.kind.as_str() {
            "session" => {
                if let Some(m) = ev.get_str("model") {
                    return Some(m.to_string());
                }
            }
            "model_switch" => {
                if let Some(m) = ev.get_str("model").or_else(|| ev.get_str("to")) {
                    return Some(m.to_string());
                }
            }
            _ => {}
        }
    }
    None
}

fn last_cwd_from_events(events: &[LogEvent]) -> Option<PathBuf> {
    events.iter().rev().find_map(|e| {
        if e.kind == "tool_result" {
            e.get_str("cwd")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        } else {
            None
        }
    })
}

fn print_sessions(sessions: &[session::SessionSummary], all: bool, workspace_root: &Path) {
    if sessions.is_empty() {
        if all {
            println!("No sessions found.");
        } else {
            println!(
                "No sessions found for workspace {}.",
                workspace_root.display()
            );
        }
        return;
    }
    println!(
        "{:<28} {:<20} {:<34} {:>6}  PREVIEW",
        "SESSION_ID", "STARTED", "MODEL", "EVENTS"
    );
    for s in sessions {
        println!(
            "{:<28} {:<20} {:<34} {:>6}  {}",
            s.session_id,
            s.started_ts.as_deref().unwrap_or("-"),
            s.model.as_deref().unwrap_or("-"),
            s.event_count,
            s.first_user_preview.as_deref().unwrap_or("")
        );
    }
}

fn spawn_batch_progress(mut rx: mpsc::UnboundedReceiver<ProgressEvent>, verbose: bool) {
    tokio::spawn(async move {
        let stderr_tty = std::io::stderr().is_terminal();
        let mut assistant_chars = 0usize;
        let mut assistant_preview = String::new();
        let mut assistant_started = false;
        let mut last_draw = Instant::now();
        while let Some(ev) = rx.recv().await {
            if !matches!(ev, ProgressEvent::AssistantDelta { .. }) && assistant_started {
                if stderr_tty {
                    eprint!("\r\x1b[2K");
                }
                eprintln!("[assistant] {assistant_chars} chars");
                assistant_chars = 0;
                assistant_preview.clear();
                assistant_started = false;
            }
            match ev {
                ProgressEvent::UserMessage(_) | ProgressEvent::AssistantReset | ProgressEvent::AssistantEnd => {}
                ProgressEvent::AssistantDelta { text } => {
                    if text.is_empty() {
                        continue;
                    }
                    assistant_chars += text.chars().count();
                    let flat: String = text
                        .chars()
                        .map(|c| if c.is_control() { ' ' } else { c })
                        .collect();
                    assistant_preview.push_str(&flat);
                    if assistant_preview.chars().count() > 72 {
                        let skip = assistant_preview.chars().count() - 72;
                        assistant_preview = assistant_preview.chars().skip(skip).collect();
                    }
                    if !assistant_started {
                        assistant_started = true;
                        last_draw = Instant::now() - Duration::from_secs(1);
                    }
                    if stderr_tty && last_draw.elapsed() >= Duration::from_millis(80) {
                        eprint!("\r\x1b[2K[assistant] {}", assistant_preview);
                        let _ = std::io::stderr().flush();
                        last_draw = Instant::now();
                    }
                }
                ProgressEvent::ToolStart { command } => {
                    eprintln!("[tool] $ {}", preview(&command, 200));
                }
                ProgressEvent::ToolEnd {
                    exit_code,
                    duration_ms,
                    truncated,
                    artifact,
                    note,
                    summary,
                } => {
                    let mut line = format!(
                        "[tool] exit={} duration={}ms",
                        exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "none".into()),
                        duration_ms
                    );
                    if truncated {
                        line.push_str(" truncated=true");
                    }
                    if let Some(a) = artifact {
                        line.push_str(&format!(" artifact={a}"));
                    }
                    if let Some(n) = note {
                        line.push_str(&format!(" note={}", preview(&n, 160)));
                    }
                    eprintln!("{line}");
                    if verbose && !summary.trim().is_empty() {
                        eprintln!("[tool] output: {}", preview(&summary, 240));
                    }
                }
                ProgressEvent::Info(text) => eprintln!("[info] {}", preview(&text, 400)),
                ProgressEvent::Compaction {
                    trigger,
                    pre_tokens,
                    post_tokens,
                    summary_calls,
                    summarized_groups,
                    kept_groups,
                } => eprintln!(
                    "[compact] trigger={trigger} groups {}->{} tokens ~{}->{} summary_calls={summary_calls}",
                    summarized_groups, kept_groups, pre_tokens, post_tokens
                ),
                ProgressEvent::Stats(_) => {}
            }
        }
    });
}

fn preview(s: &str, max_chars: usize) -> String {
    let flat: String = s
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .collect();
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let mut out: String = flat.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn prompt_destination() -> Result<PathBuf> {
    eprintln!(
        "onesh: last shell CWD and original workspace root are both missing. Enter a destination directory:"
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("no destination directory provided"));
    }
    let p = PathBuf::from(trimmed);
    let abs = if p.is_absolute() {
        p
    } else {
        std::env::current_dir()?.join(p)
    };
    let canon = fs::canonicalize(&abs)
        .map_err(|e| anyhow!("invalid destination '{}': {e}", abs.display()))?;
    if !canon.is_dir() {
        return Err(anyhow!(
            "destination '{}' is not a directory",
            canon.display()
        ));
    }
    Ok(canon)
}

pub async fn run_onesh(args: &[String]) -> i32 {
    match run_onesh_inner(args).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("onesh: {e:#}");
            1
        }
    }
}

async fn run_onesh_inner(args: &[String]) -> Result<i32> {
    let opts = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("onesh: {e}");
            return Ok(2);
        }
    };
    if opts.help {
        println!("{HELP}");
        return Ok(0);
    }
    if opts.version {
        println!("onesh {}", env!("CARGO_PKG_VERSION"));
        if opts.verbose {
            println!(
                "bundle: {} (target {})",
                bundle::bundle_id(),
                bundle::BUNDLE_TARGET
            );
            for (name, version, sha, license) in bundle::embedded_manifest() {
                println!("  {name} {version} sha256={sha} license={license}");
            }
        }
        return Ok(0);
    }
    if opts.licenses {
        println!("{}", bundle::license_summary());
        println!(
            "Full license texts: THIRD_PARTY_LICENSES.md and licenses/ in the source distribution."
        );
        return Ok(0);
    }

    let invocation_cwd = std::env::current_dir()?;
    let paths = XdgPaths::from_env();
    let config_path = if let Some(c) = &opts.config_path {
        let p = PathBuf::from(c);
        if p.is_absolute() {
            normalize_abs(&p)
        } else {
            normalize_abs(&invocation_cwd.join(p))
        }
    } else if let Some(env_cfg) = std::env::var_os("ONESH_CONFIG") {
        PathBuf::from(env_cfg)
    } else {
        paths.config_file()
    };
    let config = Config::load(&config_path)?;
    let cli_workspace = if let Some(c) = &opts.cwd {
        Some(resolve_cwd_arg(&invocation_cwd, c)?)
    } else {
        None
    };
    let default_workspace = cli_workspace
        .clone()
        .unwrap_or_else(|| canonical_or_normalized(&invocation_cwd));

    // --resume with no ID lists sessions and exits (config/model not required
    // beyond what was already loaded).
    if opts.resume_present && opts.resume_id.is_none() {
        let sessions = session::list_sessions(&paths, Some(&default_workspace), opts.all)?;
        print_sessions(&sessions, opts.all, &default_workspace);
        return Ok(0);
    }

    // Validate goal file early (resolve relative paths after -C per plan).
    let goal_file_contents: Option<(String, String)> = if let Some(gf) = &opts.goal {
        let raw = PathBuf::from(gf);
        let resolved = if raw.is_absolute() {
            raw
        } else {
            default_workspace.join(raw)
        };
        if !resolved.is_file() {
            return Err(anyhow!("goal file not found: {}", resolved.display()));
        }
        let content = fs::read_to_string(&resolved)
            .with_context(|| format!("reading goal file {}", resolved.display()))?;
        Some((resolved.to_string_lossy().into_owned(), content))
    } else {
        None
    };
    if opts.prompt.is_some() && opts.goal.is_some() {
        return Err(anyhow!(
            "--goal and -p/--prompt cannot be combined (goal content is the initial request)"
        ));
    }
    if (opts.check.is_some() || opts.judge.is_some())
        && opts.goal.is_none()
        && !(opts.resume_present && opts.resume_id.is_some())
    {
        return Err(anyhow!("--check/--judge require --goal"));
    }
    if opts.all && !opts.resume_present {
        return Err(anyhow!("--all is only valid with --resume"));
    }
    if opts.json
        && opts.prompt.is_none()
        && goal_file_contents.is_none()
        && !(opts.resume_present && opts.resume_id.is_some())
    {
        eprintln!("onesh: --json requires -p/--prompt, --goal, or a resumable goal session");
        return Ok(2);
    }
    // Fast non-TTY rejection for a plain interactive invocation (before any
    // session/bundle work).
    if opts.prompt.is_none()
        && goal_file_contents.is_none()
        && !(opts.resume_present && opts.resume_id.is_some())
        && !opts.json
        && !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
    {
        eprintln!(
            "onesh: no prompt provided and stdin/stdout is not a TTY; use -p <prompt> for batch mode"
        );
        return Ok(2);
    }

    // Resolve session (existing or new).
    let mut session: Option<SessionLog> = None;
    let mut workspace_root = default_workspace.clone();
    let mut initial_cwd: Option<PathBuf> = None;
    let mut recovery_truncated = 0usize;
    let mut cwd_reset_notice: Option<String> = None;
    let mut resumed_existing = false;
    if let Some(id) = &opts.resume_id {
        let path = if opts.all || cli_workspace.is_none() {
            match session::resolve_session_path(&paths, Some(&default_workspace), id, false) {
                Ok(p) => p,
                Err(_) => session::resolve_session_path(&paths, None, id, true)?,
            }
        } else {
            session::resolve_session_path(&paths, Some(&default_workspace), id, false)?
        };
        let (log, recovery) = SessionLog::open(&paths, &path)?;
        recovery_truncated = recovery.truncated_tail_bytes;
        let stored_root = log.workspace_root.clone();
        if let Some(cw) = &cli_workspace {
            if canonical_or_normalized(cw) != canonical_or_normalized(&stored_root) {
                return Err(anyhow!(
                    "session {} belongs to workspace {}, not {}",
                    log.session_id,
                    stored_root.display(),
                    cw.display()
                ));
            }
        }
        workspace_root = stored_root;
        let last_cwd = last_cwd_from_events(&log.events);
        let last_cwd_valid = last_cwd.as_ref().map(|p| p.is_dir()).unwrap_or(false);
        if last_cwd_valid {
            initial_cwd = last_cwd;
        } else if workspace_root.is_dir() {
            initial_cwd = None;
            if let Some(lc) = &last_cwd {
                cwd_reset_notice = Some(format!(
                    "last shell CWD {} no longer exists; reset to workspace root {}",
                    lc.display(),
                    workspace_root.display()
                ));
            }
        } else if std::io::stdin().is_terminal() {
            let dest = prompt_destination()?;
            workspace_root = dest.clone();
            initial_cwd = Some(dest);
        } else {
            return Err(anyhow!(
                "both last shell CWD and workspace root {} are missing; specify a destination with -C (non-interactive)",
                workspace_root.display()
            ));
        }
        session = Some(log);
        resumed_existing = true;
    }

    let ephemeral = opts.ephemeral;
    let model_ref = opts
        .model
        .clone()
        .or_else(|| std::env::var("ONESH_MODEL").ok().filter(|s| !s.is_empty()))
        .or_else(|| {
            session
                .as_ref()
                .and_then(|s| last_model_from_events(&s.events))
        })
        .or_else(|| config.model.clone())
        .ok_or_else(|| {
            anyhow!(
                "no model configured: set model in {} or pass --model (e.g. opencode-go/deepseek-v4.1-flash)",
                config_path.display()
            )
        })?;

    // Prepare runtime directories, embedded bundle, shared tmpdir and slot.
    paths.ensure_base_dirs()?;
    let bundle_install = bundle::ensure_bundle(&paths)?;
    let shared_tmp = SharedTmp::attach_or_create(
        std::env::var_os("ONESH_TMPDIR").as_deref(),
        &paths.tmp_root(),
    )?;
    let mut slot_guard: Option<SlotGuard> = None;
    if let Ok(wait_env) = std::env::var("ONESH_SLOT_WAIT") {
        let wait = wait_env == "1";
        let concurrency = std::env::var("ONESH_SLOT_CONCURRENCY")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(config.agent.concurrency)
            .max(1);
        match runtime::acquire_slot(shared_tmp.path(), concurrency, wait).await {
            Ok(g) => slot_guard = Some(g),
            Err(e) => {
                eprintln!("onesh: {e}");
                return Ok(1);
            }
        }
    }

    let session_id = session
        .as_ref()
        .map(|s| s.session_id.clone())
        .unwrap_or_else(SessionLog::new_id);
    let session_dir = if ephemeral {
        let d = shared_tmp.path().join("sessions").join(&session_id);
        ensure_dir_mode(&d, 0o700)?;
        d
    } else {
        let root_for_dir = if let Some(log) = &session {
            log.workspace_root.clone()
        } else {
            workspace_root.clone()
        };
        let d = paths
            .session_dir_for_workspace(&root_for_dir)
            .join("work")
            .join(&session_id);
        ensure_dir_mode(&d, 0o700)?;
        d
    };
    let log = match session {
        Some(log) => log,
        None => SessionLog::create(
            if ephemeral { None } else { Some(&paths) },
            &workspace_root,
            Some(session_id.clone()),
            ephemeral,
        )?,
    };

    let depth = std::env::var("ONESH_DEPTH")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(config.agent.depth);
    let mut extra_shell_env: Vec<(String, String)> = Vec::new();
    if let Ok(v) = std::env::var("ONESH_IS_CHILD") {
        extra_shell_env.push(("ONESH_IS_CHILD".into(), v));
    } else {
        extra_shell_env.push(("ONESH_IS_CHILD".into(), "0".into()));
    }
    if let Ok(v) = std::env::var("ONESH_SLOT_CONCURRENCY") {
        extra_shell_env.push(("ONESH_SLOT_CONCURRENCY".into(), v));
    } else {
        extra_shell_env.push((
            "ONESH_SLOT_CONCURRENCY".into(),
            config.agent.concurrency.to_string(),
        ));
    }
    if config_path.is_file() {
        extra_shell_env.push((
            "ONESH_CONFIG".into(),
            config_path.to_string_lossy().into_owned(),
        ));
    }

    // Determine execution mode early.
    let existing_goal = goal::existing_goal(&log.events);
    let goal_only_resume =
        resumed_existing && opts.prompt.is_none() && opts.goal.is_none() && existing_goal.is_some();
    let is_batch = opts.prompt.is_some()
        || opts.goal.is_some()
        || goal_only_resume
        || opts.json
        || !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal());

    let (progress_tx, progress_rx): (
        Option<mpsc::UnboundedSender<ProgressEvent>>,
        Option<mpsc::UnboundedReceiver<ProgressEvent>>,
    ) = if is_batch {
        let (tx, rx) = mpsc::unbounded_channel();
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    if let Some(rx) = progress_rx {
        spawn_batch_progress(rx, opts.verbose);
    }

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let agent_init = AgentInit {
        paths: paths.clone(),
        config: config.clone(),
        workspace_root: workspace_root.clone(),
        initial_cwd: initial_cwd.clone(),
        model_ref: model_ref.clone(),
        session: log,
        session_dir: session_dir.clone(),
        bin_dir: bundle_install.bin_dir.clone(),
        shared_tmp: shared_tmp.path().to_path_buf(),
        depth,
        extra_shell_env: extra_shell_env.clone(),
        progress: progress_tx.clone(),
        cancel_flag: cancel_flag.clone(),
    };
    let mut agent = match Agent::new(agent_init).await {
        Ok(a) => a,
        Err(e) => {
            eprintln!("onesh: {e:#}");
            return Ok(1);
        }
    };
    if resumed_existing {
        agent.session.append(
            "resume",
            json!({
                "cwd": initial_cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
                "workspace_root": workspace_root.to_string_lossy(),
                "truncated_tail_bytes": recovery_truncated,
                "model": agent.model.full_id,
            }),
        )?;
        if recovery_truncated > 0 {
            eprintln!(
                "onesh: recovered session {} (dropped {} truncated trailing byte(s))",
                agent.session_id(),
                recovery_truncated
            );
        }
        if let Some(notice) = &cwd_reset_notice {
            agent.emit(ProgressEvent::Info(notice.clone()));
            agent.session.append("notice", json!({"text": notice}))?;
        }
        agent.session.append(
            "checkpoint",
            json!({
                "resumed": true,
                "recovered_truncated_bytes": recovery_truncated,
            }),
        )?;
    }

    // Batch Ctrl+C handling: first cancels current command, second aborts.
    if is_batch {
        let cancel_handle = agent.shell.cancel_handle();
        let flag = cancel_flag.clone();
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        tokio::spawn(async move {
            loop {
                if tokio::signal::ctrl_c().await.is_err() {
                    break;
                }
                let n = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if n == 1 {
                    cancel_handle.cancel();
                } else {
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    cancel_handle.cancel();
                }
            }
        });
    }

    // ---------------- Goal mode ----------------
    let requested_goal: Option<GoalSpec> = if let Some((path_display, content)) = goal_file_contents
    {
        let judge = opts.judge.clone().or_else(|| {
            if opts.check.is_some() {
                // --check alone is the whole completion condition unless
                // --judge is explicitly provided.
                None
            } else {
                let configured = config.goal.judge.trim();
                if configured.is_empty() {
                    Some("inherit".into())
                } else {
                    Some(configured.to_string())
                }
            }
        });
        Some(GoalSpec::new(
            Some(path_display),
            content,
            opts.check.clone(),
            judge,
        ))
    } else {
        None
    };
    if requested_goal.is_some() || goal_only_resume {
        let mut effective = goal::prepare_goal(&mut agent, requested_goal).await?;
        if opts.check.is_none() && opts.judge.is_none() {
            // Reuse stored spec fields; nothing to override.
        }
        if effective.path.is_none() {
            effective.path = Some("<inline>".into());
        }
        let result = goal::run_goal(&mut agent, &effective).await?;
        drop(slot_guard);
        if opts.json {
            let out = json!({
                "session_id": agent.session_id(),
                "model": agent.model.full_id,
                "goal_status": result.status,
                "attempts": result.attempts,
                "exit_code": result.exit_code,
                "final_answer": result.final_answer,
                "missing": result.missing,
                "judge_error": result.judge_error,
                "stats": agent.snapshot(),
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else {
            if !result.final_answer.is_empty() {
                println!("{}", result.final_answer);
            }
            eprintln!(
                "[goal] status={} attempts={} missing={}",
                result.status,
                result.attempts,
                result.missing.len()
            );
        }
        return Ok(result.exit_code);
    }

    // ---------------- Single batch turn ----------------
    if let Some(prompt) = opts.prompt.clone() {
        let outcome = match agent.run_turn(Some(&prompt)).await {
            Ok(o) => o,
            Err(e) => {
                if cancel_flag.load(std::sync::atomic::Ordering::SeqCst) {
                    eprintln!("onesh: interrupted; session history saved");
                    return Ok(130);
                }
                return Err(e);
            }
        };
        drop(slot_guard);
        if opts.json {
            let out = json!({
                "session_id": agent.session_id(),
                "model": agent.model.full_id,
                "final_answer": outcome.final_answer,
                "stats": outcome.stats,
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else {
            println!("{}", outcome.final_answer);
        }
        return Ok(0);
    }

    // ---------------- TUI ----------------
    if opts.json {
        eprintln!("onesh: --json requires -p/--prompt, --goal, or a resumable goal session");
        return Ok(2);
    }
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        eprintln!(
            "onesh: no prompt provided and stdin/stdout is not a TTY; use -p <prompt> for batch mode"
        );
        return Ok(2);
    }
    agent.set_progress(None);
    let tui_res = crate::tui::run_tui(agent, paths, config_path, extra_shell_env).await;
    drop(slot_guard);
    match tui_res {
        Ok(()) => Ok(0),
        Err(e) => {
            eprintln!("onesh: TUI error: {e:#}");
            Ok(1)
        }
    }
}

#[allow(dead_code)]
fn _use_traits(_: &dyn Write) {}
