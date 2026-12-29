//! `agent` CLI: thin wrapper around a batch OneSH run.
//! Default remaining depth is parent-1 (parent default 1, child 0), shared
//! concurrency slots default to 10 excluding the parent, stdout is the final
//! answer, stderr is progress, and the exit code is success/failure.

use anyhow::{anyhow, Result};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::config::Config;
use crate::paths::XdgPaths;
use crate::runtime::SharedTmp;
use crate::util::ensure_dir_mode;

const AGENT_HELP: &str = "\
Usage: agent [OPTIONS] <prompt...>
  -C, --cwd <dir>     Workspace root for the child (relative to current shell CWD)
      --depth <n>     Explicit remaining depth for the child (<= parent remaining - 1)
      --model <id>    Model override (defaults to inherited ONESH_MODEL/config)
      --help          Show this help
";

pub fn run_agent_cli(args: &[String]) -> i32 {
    match run_agent_inner(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("agent: {e:#}");
            2
        }
    }
}

fn run_agent_inner(args: &[String]) -> Result<i32> {
    let mut cwd_override: Option<String> = None;
    let mut depth_override: Option<u32> = None;
    let mut model_override: Option<String> = None;
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut i = 0usize;
    let mut positional_only = false;
    while i < args.len() {
        let a = &args[i];
        if positional_only {
            prompt_parts.push(a.clone());
            i += 1;
            continue;
        }
        match a.as_str() {
            "--" => positional_only = true,
            "-h" | "--help" => {
                print!("{AGENT_HELP}");
                return Ok(0);
            }
            "-C" | "--cwd" => {
                i += 1;
                cwd_override = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow!("-C requires a directory argument"))?
                        .clone(),
                );
            }
            "--depth" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| anyhow!("--depth requires an argument"))?;
                depth_override = Some(
                    v.parse::<u32>()
                        .map_err(|_| anyhow!("invalid --depth value '{v}'"))?,
                );
            }
            "--model" => {
                i += 1;
                model_override = Some(
                    args.get(i)
                        .ok_or_else(|| anyhow!("--model requires an argument"))?
                        .clone(),
                );
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(anyhow!("unknown option '{other}' (see agent --help)"));
            }
            _ => prompt_parts.push(a.clone()),
        }
        i += 1;
    }
    let prompt = prompt_parts.join(" ");
    if prompt.trim().is_empty() {
        return Err(anyhow!(
            "missing prompt (usage: agent [OPTIONS] <prompt...>)"
        ));
    }

    let paths = XdgPaths::from_env();
    let cfg_path = std::env::var_os("ONESH_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.config_file());
    let cfg = Config::load(&cfg_path).unwrap_or_default();

    let parent_remaining: u32 = std::env::var("ONESH_DEPTH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(cfg.agent.depth);
    if parent_remaining == 0 {
        return Err(anyhow!(
            "recursion depth limit reached (remaining depth is 0); refusing to spawn a child"
        ));
    }
    let allowed_child_depth = parent_remaining - 1;
    let child_depth = match depth_override {
        Some(n) => {
            if n > allowed_child_depth {
                return Err(anyhow!(
                    "explicit --depth {n} exceeds allowed child remaining depth {allowed_child_depth}"
                ));
            }
            n
        }
        None => allowed_child_depth,
    };

    let current_dir = std::env::current_dir()?;
    let child_cwd = if let Some(dir) = &cwd_override {
        let p = PathBuf::from(dir);
        let joined = if p.is_absolute() {
            p
        } else {
            current_dir.join(p)
        };
        let canon = std::fs::canonicalize(&joined)
            .map_err(|e| anyhow!("cannot resolve -C directory '{}': {e}", joined.display()))?;
        if !canon.is_dir() {
            return Err(anyhow!("-C path '{}' is not a directory", canon.display()));
        }
        canon
    } else {
        std::fs::canonicalize(&current_dir).unwrap_or(current_dir)
    };

    let is_child_caller = std::env::var("ONESH_IS_CHILD").ok().as_deref() == Some("1");
    let slot_wait = !is_child_caller;
    let concurrency = std::env::var("ONESH_SLOT_CONCURRENCY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(cfg.agent.concurrency)
        .max(1);

    // Join the parent's shared tmpdir or create one for standalone use; hold it
    // until the child exits.
    let mut standalone_tmp: Option<SharedTmp> = None;
    let shared_tmp_path: PathBuf = match std::env::var_os("ONESH_TMPDIR") {
        Some(v) if PathBuf::from(&v).is_dir() => PathBuf::from(v),
        _ => {
            ensure_dir_mode(&paths.tmp_root(), 0o700).ok();
            let st = SharedTmp::create(&paths.tmp_root())?;
            let p = st.path().to_path_buf();
            standalone_tmp = Some(st);
            p
        }
    };

    let exe = resolve_child_exe()?;
    let model_ref = model_override
        .or_else(|| std::env::var("ONESH_MODEL").ok().filter(|s| !s.is_empty()))
        .or_else(|| cfg.model.clone());

    let mut cmd = Command::new(&exe);
    cmd.arg("-C").arg(&child_cwd);
    cmd.arg("--ephemeral");
    cmd.arg("-p").arg(&prompt);
    if let Some(m) = &model_ref {
        cmd.arg("--model").arg(m);
    }
    cmd.env("ONESH_FORCE_MAIN", "1");
    cmd.env("ONESH_DEPTH", child_depth.to_string());
    cmd.env("ONESH_SLOT_WAIT", if slot_wait { "1" } else { "0" });
    cmd.env("ONESH_SLOT_CONCURRENCY", concurrency.to_string());
    cmd.env("ONESH_IS_CHILD", "1");
    cmd.env("ONESH_TMPDIR", &shared_tmp_path);
    if let Some(t) = &standalone_tmp {
        cmd.env("ONESH_TMPDIR", t.path());
    }
    if let Some(m) = &model_ref {
        cmd.env("ONESH_MODEL", m);
    }
    if cfg_path.is_file() {
        cmd.env("ONESH_CONFIG", &cfg_path);
    }
    cmd.stdin(Stdio::inherit());
    cmd.stdout(Stdio::inherit());
    cmd.stderr(Stdio::inherit());

    let status = cmd
        .status()
        .map_err(|e| anyhow!("failed to spawn child onesh '{}': {e}", exe.display()))?;
    drop(standalone_tmp);
    Ok(exit_code_from_status(status))
}

fn resolve_child_exe() -> Result<PathBuf> {
    if let Some(v) = std::env::var_os("ONESH_EXE") {
        let p = PathBuf::from(v);
        if p.is_file() {
            return Ok(p);
        }
    }
    let current = std::env::current_exe()?;
    if let Some(dir) = current.parent() {
        let sibling = dir.join("onesh");
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    if current
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n == "onesh")
        .unwrap_or(false)
    {
        return Ok(current);
    }
    Err(anyhow!(
        "cannot locate onesh executable (tried ONESH_EXE and sibling of {})",
        current.display()
    ))
}

fn exit_code_from_status(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        code
    } else {
        use std::os::unix::process::ExitStatusExt;
        status.signal().map(|s| 128 + s).unwrap_or(1)
    }
}
