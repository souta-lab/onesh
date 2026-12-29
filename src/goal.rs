use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::agent_loop::Agent;
use crate::provider::ChatMessage;
use crate::session::LogEvent;
use crate::util::{ensure_dir_mode, floor_char_boundary, sha256_hex};

pub const JUDGE_SYSTEM_PROMPT: &str = "\
You are an independent goal judge for a coding-agent session.
You receive the user's goal, the agent's final answer, the workspace diff, and verification evidence.
Judge strictly from evidence: claims without supporting verification evidence are insufficient.
Respond with ONLY a JSON object of the form {\"met\": true|false, \"missing\": [\"...\"]}.
- Set \"met\": true only when every requirement of the goal is demonstrably satisfied.
- When not met, list the concrete missing conditions in \"missing\".
- Do not call tools. Do not include any text outside the JSON object.";

#[derive(Clone, Debug)]
pub struct GoalSpec {
    pub path: Option<String>,
    pub content: String,
    pub content_hash: String,
    pub check: Option<String>,
    pub judge: Option<String>,
}

impl GoalSpec {
    pub fn new(
        path: Option<String>,
        content: String,
        check: Option<String>,
        judge: Option<String>,
    ) -> Self {
        let content_hash = sha256_hex(content.as_bytes());
        Self {
            path,
            content,
            content_hash,
            check,
            judge,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CheckResult {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub output_hash: String,
    pub preview: String,
    pub stdout_artifact: Option<String>,
    pub stderr_artifact: Option<String>,
    pub seq: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct JudgeResult {
    pub met: bool,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct GoalRunResult {
    pub status: String,
    pub attempts: u32,
    pub final_answer: String,
    pub missing: Vec<String>,
    pub exit_code: i32,
    pub judge_error: Option<String>,
}

/// Load an existing goal record from session events (first goal event).
pub fn existing_goal(events: &[LogEvent]) -> Option<GoalSpec> {
    events.iter().find(|e| e.kind == "goal").and_then(|e| {
        Some(GoalSpec {
            path: e.get_str("path").map(|s| s.to_string()),
            content: e.get_str("content")?.to_string(),
            content_hash: e.get_str("content_hash")?.to_string(),
            check: e.get_str("check").map(|s| s.to_string()),
            judge: e.get_str("judge").map(|s| s.to_string()),
        })
    })
}

/// Register or validate the goal; ensures the initial user request is injected
/// exactly once (no double injection when resuming).
pub async fn prepare_goal(agent: &mut Agent, requested: Option<GoalSpec>) -> Result<GoalSpec> {
    let existing = existing_goal(&agent.session.events);
    let spec = match (existing, requested) {
        (Some(prev), Some(req)) => {
            if prev.content_hash != req.content_hash {
                return Err(anyhow!(
                    "this session already has a different goal (sha256 {}); start a new session instead of double-injecting a goal",
                    prev.content_hash
                ));
            }
            if prev.check != req.check || prev.judge != req.judge {
                return Err(anyhow!(
                    "this session already has a goal with different --check/--judge settings; resume without overriding them or start a new session"
                ));
            }
            prev
        }
        (Some(prev), None) => prev,
        (None, Some(req)) => {
            agent.session.append(
                "goal",
                json!({
                    "path": req.path,
                    "content": req.content,
                    "content_hash": req.content_hash,
                    "check": req.check,
                    "judge": req.judge,
                }),
            )?;
            req
        }
        (None, None) => {
            return Err(anyhow!("no goal configured or stored in this session"));
        }
    };
    // Inject the initial user request once.
    let has_goal_init = agent
        .session
        .events
        .iter()
        .any(|e| e.kind == "user" && e.get_str("source") == Some("goal_init"));
    if !has_goal_init {
        agent.add_user_message_logged(&spec.content, "goal_init", true)?;
    }
    // If a previous attempt logged not_met but crashed before appending its
    // follow-up user message, restore that follow-up now.
    restore_missing_followup(agent)?;
    agent.goal_context = Some(if let Some(p) = &spec.path {
        format!("Goal file: {p}\n{}", spec.content)
    } else {
        spec.content.clone()
    });
    Ok(spec)
}

fn restore_missing_followup(agent: &mut Agent) -> Result<()> {
    let events = &agent.session.events;
    let Some(last_status_idx) = events.iter().rposition(|e| e.kind == "goal_status") else {
        return Ok(());
    };
    let status = events[last_status_idx].get_str("status").unwrap_or("");
    if status != "not_met" && status != "stagnated" && status != "max_resumes" {
        return Ok(());
    }
    let has_followup = events[last_status_idx + 1..]
        .iter()
        .any(|e| e.kind == "user" && e.get_str("source") == Some("goal_missing"));
    if !has_followup {
        let missing: Vec<String> = events[last_status_idx]
            .data
            .get("missing")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let followup = format_followup(&missing);
        agent.add_user_message_logged(&followup, "goal_missing", true)?;
    }
    Ok(())
}

pub fn format_followup(missing: &[String]) -> String {
    let mut s = String::from("不足条件:\n");
    for (i, m) in missing.iter().enumerate() {
        s.push_str(&format!("{}. {}\n", i + 1, m));
    }
    s.push_str("上記の不足条件を満たすよう作業を続け、変更後に検証結果を報告してください。");
    s
}

/// Run the goal loop until met, paused (stagnation/max resumes), judge error,
/// or interrupted. Assumes `prepare_goal` was called.
pub async fn run_goal(agent: &mut Agent, spec: &GoalSpec) -> Result<GoalRunResult> {
    let max_resumes = agent.config.goal.max_resumes;
    let stagnation_limit = agent.config.goal.stagnation_limit.max(1);
    let prior_statuses: Vec<&LogEvent> = agent
        .session
        .events
        .iter()
        .filter(|e| e.kind == "goal_status")
        .collect();

    // If the stored goal is already met, do not rerun it.
    if let Some(last) = prior_statuses.last() {
        if last.get_str("status") == Some("met") {
            return Ok(GoalRunResult {
                status: "met".into(),
                attempts: prior_statuses.len() as u32,
                final_answer: last.get_str("final_answer").unwrap_or("").to_string(),
                missing: Vec::new(),
                exit_code: 0,
                judge_error: None,
            });
        }
    }
    let mut completed_attempts = prior_statuses.len() as u32;
    if completed_attempts > max_resumes {
        return Ok(GoalRunResult {
            status: "max_resumes".into(),
            attempts: completed_attempts,
            final_answer: String::new(),
            missing: Vec::new(),
            exit_code: 1,
            judge_error: None,
        });
    }
    let mut stagnation_count: u32 = 0;
    let mut last_signature: Option<String> = None;
    if let Some(last) = prior_statuses.last() {
        let st = last.get_str("status").unwrap_or("");
        if st == "not_met" || st == "stagnated" {
            stagnation_count = last.get_u64("stagnation_count").unwrap_or(0) as u32;
            last_signature = last.get_str("stagnation_signature").map(|s| s.to_string());
        }
    }

    loop {
        completed_attempts += 1;
        let attempt = completed_attempts;
        agent.emit(crate::agent_loop::ProgressEvent::Info(format!(
            "goal attempt {attempt}"
        )));
        let turn = agent.run_turn(None).await?;
        let final_answer = turn.final_answer.clone();

        // 1. --check command (only exit 0 proceeds to Judge).
        let mut check_result: Option<CheckResult> = None;
        let mut check_failed_missing: Option<Vec<String>> = None;
        if let Some(cmd) = &spec.check {
            let cr = run_check_command(agent, cmd).await?;
            if cr.exit_code == Some(0) && !cr.timed_out {
                check_result = Some(cr);
            } else {
                let reason = if cr.timed_out {
                    format!("verification command timed out: {cmd}")
                } else {
                    format!(
                        "verification command failed (exit {}): {cmd}",
                        cr.exit_code
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "none".into())
                    )
                };
                let detail = truncate_for_prompt(&cr.preview, 1600);
                check_result = Some(cr);
                check_failed_missing = Some(vec![format!("{reason}\n{detail}")]);
            }
        }

        // 2. Diff evidence (also used as verification signature when no check).
        let diff = collect_diff(&agent.workspace_root).await;
        let tool_hash = recent_tool_results_hash(&agent.session.events);

        // 3. Judge (unless check failed; check-only success means met).
        let judge_enabled = spec.judge.is_some();
        let mut missing: Vec<String>;
        let met: bool;
        let mut judge_error: Option<String> = None;
        let mut judge_model_used: Option<String> = None;
        let check_exit = check_result.as_ref().and_then(|c| c.exit_code);
        let check_hash = check_result.as_ref().map(|c| c.output_hash.clone());

        if let Some(fail) = check_failed_missing {
            met = false;
            missing = fail;
        } else if !judge_enabled {
            met = true;
            missing = Vec::new();
        } else {
            let judge_spec = spec.judge.as_deref().unwrap_or("inherit");
            let client = agent.judge_client(judge_spec, attempt).await?;
            judge_model_used = Some(client.model.full_id.clone());
            let evidence =
                build_judge_evidence(agent, spec, &final_answer, &diff, check_result.as_ref());
            let evidence_hash = sha256_hex(evidence.as_bytes());
            match client
                .chat_with(
                    JUDGE_SYSTEM_PROMPT,
                    &[ChatMessage::user(evidence)],
                    Vec::new(),
                )
                .await
            {
                Ok(resp) => {
                    let content = resp.message.content.unwrap_or_default();
                    match parse_judge_response(&content) {
                        Ok(jr) => {
                            met = jr.met;
                            missing = jr.missing;
                            let judge_ev = json!({
                                "attempt": attempt,
                                "met": met,
                                "missing": missing,
                                "judge_model": judge_model_used,
                                "evidence_hash": evidence_hash,
                                "check_exit": check_exit,
                                "check_output_hash": check_hash,
                                "diff_hash": diff.full_hash,
                                "usage": resp.usage,
                            });
                            agent.session.append("judge", judge_ev)?;
                        }
                        Err(e) => {
                            judge_error = Some(e.to_string());
                            met = false;
                            missing = Vec::new();
                            agent.session.append(
                                "judge",
                                json!({
                                    "attempt": attempt,
                                    "met": Value::Null,
                                    "missing": [],
                                    "judge_model": judge_model_used,
                                    "evidence_hash": evidence_hash,
                                    "error": error_to_string(&e),
                                }),
                            )?;
                        }
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    judge_error = Some(msg.clone());
                    met = false;
                    missing = Vec::new();
                    agent.session.append(
                        "judge",
                        json!({
                            "attempt": attempt,
                            "met": Value::Null,
                            "missing": [],
                            "judge_model": judge_model_used,
                            "evidence_hash": evidence_hash,
                            "error": msg,
                        }),
                    )?;
                }
            }
        }

        if let Some(err) = judge_error {
            agent.session.append(
                "goal_status",
                json!({
                    "status": "judge_error",
                    "attempt": attempt,
                    "judge_error": err,
                    "final_answer": final_answer,
                }),
            )?;
            agent.emit(crate::agent_loop::ProgressEvent::Info(format!(
                "goal judge error: {err}"
            )));
            return Ok(GoalRunResult {
                status: "judge_error".into(),
                attempts: attempt,
                final_answer,
                missing,
                exit_code: 2,
                judge_error: Some(err),
            });
        }

        if met {
            agent.session.append(
                "goal_status",
                json!({
                    "status": "met",
                    "attempt": attempt,
                    "resumes_used": attempt.saturating_sub(1),
                    "final_answer": final_answer,
                    "check_exit": check_exit,
                    "check_output_hash": check_hash,
                    "diff_hash": diff.full_hash,
                }),
            )?;
            agent.emit(crate::agent_loop::ProgressEvent::Info(format!(
                "goal met after {attempt} attempt(s)"
            )));
            return Ok(GoalRunResult {
                status: "met".into(),
                attempts: attempt,
                final_answer,
                missing: Vec::new(),
                exit_code: 0,
                judge_error: None,
            });
        }

        if missing.is_empty() {
            missing.push("goal not met (judge provided no missing details)".into());
        }

        // 4. Stagnation detection: same reason + unchanged verification evidence.
        let reason_hash = sha256_hex(missing.join("\n").as_bytes());
        let verification_key = format!(
            "check_exit={:?};check_hash={};diff_hash={};tool_hash={}",
            check_exit,
            check_hash.as_deref().unwrap_or(""),
            diff.full_hash,
            tool_hash
        );
        let signature = format!(
            "{}:{}",
            reason_hash,
            sha256_hex(verification_key.as_bytes())
        );
        if last_signature.as_deref() == Some(signature.as_str()) {
            stagnation_count += 1;
        } else {
            stagnation_count = 1;
        }
        last_signature = Some(signature.clone());

        if stagnation_count >= stagnation_limit {
            agent.session.append(
                "goal_status",
                json!({
                    "status": "stagnated",
                    "attempt": attempt,
                    "missing": missing,
                    "stagnation_signature": signature,
                    "stagnation_count": stagnation_count,
                    "check_exit": check_exit,
                    "check_output_hash": check_hash,
                    "diff_hash": diff.full_hash,
                    "final_answer": final_answer,
                }),
            )?;
            agent.emit(crate::agent_loop::ProgressEvent::Info(format!(
                "goal paused: stagnant for {stagnation_count} consecutive attempts"
            )));
            return Ok(GoalRunResult {
                status: "stagnated".into(),
                attempts: attempt,
                final_answer,
                missing,
                exit_code: 1,
                judge_error: None,
            });
        }

        let resumes_used = attempt.saturating_sub(1);
        if resumes_used >= max_resumes {
            agent.session.append(
                "goal_status",
                json!({
                    "status": "max_resumes",
                    "attempt": attempt,
                    "resumes_used": resumes_used,
                    "missing": missing,
                    "stagnation_signature": signature,
                    "stagnation_count": stagnation_count,
                    "final_answer": final_answer,
                }),
            )?;
            agent.emit(crate::agent_loop::ProgressEvent::Info(format!(
                "goal paused: max resumes reached ({max_resumes})"
            )));
            return Ok(GoalRunResult {
                status: "max_resumes".into(),
                attempts: attempt,
                final_answer,
                missing,
                exit_code: 1,
                judge_error: None,
            });
        }

        // 5. Log not_met and append missing conditions to the end, then resume.
        agent.session.append(
            "goal_status",
            json!({
                "status": "not_met",
                "attempt": attempt,
                "resumes_used": resumes_used,
                "missing": missing,
                "stagnation_signature": signature,
                "stagnation_count": stagnation_count,
                "check_exit": check_exit,
                "check_output_hash": check_hash,
                "diff_hash": diff.full_hash,
                "final_answer": final_answer,
                "judge_model": judge_model_used,
            }),
        )?;
        let followup = format_followup(&missing);
        agent.add_user_message_logged(&followup, "goal_missing", true)?;
        agent.emit(crate::agent_loop::ProgressEvent::Info(format!(
            "goal not met on attempt {attempt}; resuming with {} missing condition(s)",
            missing.len()
        )));
    }
}

fn error_to_string(e: &anyhow::Error) -> String {
    e.to_string()
}

pub fn parse_judge_response(text: &str) -> Result<JudgeResult> {
    let trimmed = text.trim();
    let unfenced = if trimmed.starts_with("```") {
        let after_first = trimmed
            .find('\n')
            .map(|i| &trimmed[i + 1..])
            .unwrap_or(trimmed);
        after_first
            .trim_end()
            .strip_suffix("```")
            .map(|s| s.trim())
            .unwrap_or(after_first)
    } else {
        trimmed
    };
    let candidate = if let Ok(v) = serde_json::from_str::<Value>(unfenced) {
        v
    } else {
        let start = unfenced
            .find('{')
            .ok_or_else(|| anyhow!("invalid judge response: no JSON object"))?;
        let end = unfenced
            .rfind('}')
            .ok_or_else(|| anyhow!("invalid judge response: no closing }}"))?;
        if end <= start {
            return Err(anyhow!("invalid judge response: malformed JSON"));
        }
        serde_json::from_str::<Value>(&unfenced[start..=end])
            .map_err(|e| anyhow!("invalid judge response JSON: {e}"))?
    };
    let obj = candidate
        .as_object()
        .ok_or_else(|| anyhow!("invalid judge response: not a JSON object"))?;
    let met = obj
        .get("met")
        .and_then(|v| v.as_bool())
        .ok_or_else(|| anyhow!("invalid judge response: missing boolean 'met'"))?;
    let missing = match obj.get("missing") {
        Some(Value::Array(arr)) => {
            let mut out = Vec::new();
            for item in arr {
                match item.as_str() {
                    Some(s) => out.push(s.to_string()),
                    None => {
                        return Err(anyhow!(
                            "invalid judge response: 'missing' must contain strings"
                        ))
                    }
                }
            }
            out
        }
        Some(Value::Null) | None => Vec::new(),
        _ => {
            return Err(anyhow!(
                "invalid judge response: 'missing' must be an array of strings"
            ))
        }
    };
    Ok(JudgeResult { met, missing })
}

#[derive(Clone, Debug, Default)]
pub struct DiffInfo {
    pub is_git: bool,
    pub status_text: String,
    pub stat_text: String,
    pub patch_preview: String,
    pub full_hash: String,
}

pub async fn collect_diff(workspace_root: &Path) -> DiffInfo {
    let check = tokio::process::Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .await;
    let Ok(check) = check else {
        return DiffInfo::default();
    };
    if !check.status.success() || String::from_utf8_lossy(&check.stdout).trim() != "true" {
        return DiffInfo::default();
    }
    let status_out = git_capture(workspace_root, &["status", "--porcelain"]).await;
    let stat_out = git_capture(workspace_root, &["diff", "--no-color", "--stat"]).await;
    let patch_out = git_capture(workspace_root, &["diff", "--no-color"]).await;
    let mut hasher_input = Vec::new();
    hasher_input.extend_from_slice(status_out.as_bytes());
    hasher_input.extend_from_slice(stat_out.as_bytes());
    hasher_input.extend_from_slice(patch_out.as_bytes());
    let full_hash = sha256_hex(&hasher_input);
    let patch_preview = truncate_for_prompt(&patch_out, 6000);
    DiffInfo {
        is_git: true,
        status_text: truncate_for_prompt(&status_out, 2000),
        stat_text: truncate_for_prompt(&stat_out, 2000),
        patch_preview,
        full_hash,
    }
}

async fn git_capture(workspace_root: &Path, args: &[&str]) -> String {
    let fut = tokio::process::Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(args)
        .output();
    match tokio::time::timeout(Duration::from_secs(30), fut).await {
        Ok(Ok(out)) => {
            let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                s.push_str(&format!("\n[git exited {}: {}]", out.status, err.trim()));
            }
            s
        }
        Ok(Err(e)) => format!("[git failed: {e}]"),
        Err(_) => "[git timed out]".to_string(),
    }
}

pub async fn run_check_command(agent: &mut Agent, command: &str) -> Result<CheckResult> {
    let started = Instant::now();
    let seq = agent.session.next_seq();
    let artifacts_dir = agent.paths.artifacts_dir(agent.session_id());
    ensure_dir_mode(&artifacts_dir, 0o700)?;
    let max_output = agent.config.tools.max_output_bytes.max(1024);

    let mut cmd = tokio::process::Command::new("bash");
    cmd.arg("--noprofile")
        .arg("--norc")
        .arg("-c")
        .arg(command)
        .current_dir(&agent.workspace_root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // Filtered environment similar to the persistent shell.
    let mut env: std::collections::HashMap<std::ffi::OsString, std::ffi::OsString> =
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
    let api_keys: Vec<_> = env
        .keys()
        .filter(|k| k.to_string_lossy().ends_with("_API_KEY"))
        .cloned()
        .collect();
    for k in api_keys {
        env.remove(&k);
    }
    let old_path = env
        .get(std::ffi::OsStr::new("PATH"))
        .cloned()
        .unwrap_or_default();
    let mut new_path = std::ffi::OsString::from(agent.bin_dir.as_os_str());
    if !old_path.is_empty() {
        new_path.push(":");
        new_path.push(old_path);
    }
    env.insert("PATH".into(), new_path);
    env.insert(
        "ONESH_ROOT".into(),
        agent.workspace_root.as_os_str().to_os_string(),
    );
    env.insert("ONESH_SESSION_ID".into(), agent.session_id().into());
    env.insert(
        "ONESH_SESSION_DIR".into(),
        agent.session_dir.as_os_str().to_os_string(),
    );
    env.insert("ONESH_DEPTH".into(), agent.depth.to_string().into());
    env.insert(
        "ONESH_TMPDIR".into(),
        agent.shared_tmp.as_os_str().to_os_string(),
    );
    cmd.env_clear();
    for (k, v) in env {
        cmd.env(k, v);
    }

    let timeout_secs = if agent.config.tools.command_timeout_secs > 0 {
        agent.config.tools.command_timeout_secs.max(1800)
    } else {
        1800
    };
    let output = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output()).await;
    let (exit_code, timed_out, stdout, stderr) = match output {
        Ok(Ok(out)) => (out.status.code(), false, out.stdout, out.stderr),
        Ok(Err(e)) => (
            None,
            false,
            Vec::new(),
            format!("failed to run check command: {e}").into_bytes(),
        ),
        Err(_) => (None, true, Vec::new(), Vec::new()),
    };
    let duration_ms = started.elapsed().as_millis();
    let mut hash_input = Vec::new();
    hash_input.extend_from_slice(format!("exit={:?};timeout={};", exit_code, timed_out).as_bytes());
    hash_input.extend_from_slice(&stdout);
    hash_input.extend_from_slice(b"\0");
    hash_input.extend_from_slice(&stderr);
    let output_hash = sha256_hex(&hash_input);

    let mut artifacts: (Option<String>, Option<String>) = (None, None);
    let stdout_preview = preview_and_save(
        &stdout,
        &artifacts_dir.join(format!("{seq:06}-check-stdout.txt")),
        max_output,
        &mut artifacts.0,
    )?;
    let stderr_preview = preview_and_save(
        &stderr,
        &artifacts_dir.join(format!("{seq:06}-check-stderr.txt")),
        max_output,
        &mut artifacts.1,
    )?;
    let preview = format!(
        "exit_code: {}\ntimed_out: {}\nstdout:\n{}\nstderr:\n{}",
        exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "none".into()),
        timed_out,
        stdout_preview,
        stderr_preview
    );
    agent.session.append(
        "check",
        json!({
            "command": command,
            "exit_code": exit_code,
            "timed_out": timed_out,
            "output_hash": output_hash,
            "stdout_artifact": artifacts.0,
            "stderr_artifact": artifacts.1,
            "preview": truncate_for_prompt(&preview, 4000),
            "duration_ms": duration_ms as u64,
        }),
    )?;
    Ok(CheckResult {
        exit_code,
        timed_out,
        output_hash,
        preview,
        stdout_artifact: artifacts.0,
        stderr_artifact: artifacts.1,
        seq: Some(seq),
    })
}

fn preview_and_save(
    bytes: &[u8],
    artifact_path: &Path,
    max: usize,
    artifact_out: &mut Option<String>,
) -> Result<String> {
    if bytes.len() <= max {
        return Ok(String::from_utf8_lossy(bytes).into_owned());
    }
    fs::write(artifact_path, bytes)?;
    let _ = fs::set_permissions(artifact_path, fs::Permissions::from_mode(0o600));
    *artifact_out = Some(artifact_path.to_string_lossy().into_owned());
    let head_len = if bytes.len() > max / 2 {
        let mut h = max / 2;
        while h > 0 && std::str::from_utf8(&bytes[..h]).is_err() {
            h -= 1;
        }
        h
    } else {
        bytes.len()
    };
    let tail_len = max.saturating_sub(head_len);
    let mut tail_start = bytes.len().saturating_sub(tail_len);
    while tail_start < bytes.len() && std::str::from_utf8(&bytes[tail_start..]).is_err() {
        tail_start += 1;
    }
    let head = String::from_utf8_lossy(&bytes[..head_len]);
    let tail = String::from_utf8_lossy(&bytes[tail_start..]);
    let omitted = bytes
        .len()
        .saturating_sub(head_len + (bytes.len() - tail_start));
    Ok(format!(
        "{head}\n[... {omitted} bytes omitted; full output saved to {} ...]\n{tail}",
        artifact_path.display()
    ))
}

fn recent_tool_results_hash(events: &[LogEvent]) -> String {
    let results: Vec<&LogEvent> = events
        .iter()
        .rev()
        .filter(|e| e.kind == "tool_result")
        .take(5)
        .collect();
    let mut input = String::new();
    for e in results.into_iter().rev() {
        input.push_str(&format!(
            "{}:{}:{}:{}\n",
            e.seq,
            e.get_str("exit_code").unwrap_or(""),
            e.get_str("content").unwrap_or(""),
            e.get_str("state_lost").unwrap_or("")
        ));
    }
    sha256_hex(input.as_bytes())
}

fn build_judge_evidence(
    agent: &Agent,
    spec: &GoalSpec,
    final_answer: &str,
    diff: &DiffInfo,
    check: Option<&CheckResult>,
) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "# Goal ({}, sha256:{})\n{}\n\n",
        spec.path.clone().unwrap_or_else(|| "<inline>".into()),
        spec.content_hash,
        spec.content
    ));
    s.push_str(&format!("# Final answer\n{final_answer}\n\n"));
    s.push_str("# Workspace diff\n");
    if diff.is_git {
        s.push_str(&format!("git status:\n{}\n", diff.status_text));
        s.push_str(&format!("git diff --stat:\n{}\n", diff.stat_text));
        s.push_str(&format!("git diff (truncated):\n{}\n", diff.patch_preview));
    } else {
        s.push_str("(workspace is not a git repository; no diff available)\n");
    }
    s.push('\n');
    s.push_str("# Verification evidence\n");
    if let Some(c) = check {
        s.push_str(&format!(
            "check command: {}\nexit_code: {:?}\ntimed_out: {}\noutput_hash: {}\n{}\n",
            spec.check.clone().unwrap_or_default(),
            c.exit_code,
            c.timed_out,
            c.output_hash,
            truncate_for_prompt(&c.preview, 6000)
        ));
        if let Some(a) = &c.stdout_artifact {
            s.push_str(&format!("check stdout artifact: {a}\n"));
        }
        if let Some(a) = &c.stderr_artifact {
            s.push_str(&format!("check stderr artifact: {a}\n"));
        }
    } else if spec.check.is_some() {
        s.push_str("(check command did not pass)\n");
    } else {
        s.push_str("(no --check command was configured; rely on the transcript evidence below)\n");
    }
    s.push_str("\nRecent tool results:\n");
    let mut count = 0;
    for ev in agent.session.events.iter().rev() {
        if ev.kind != "tool_result" {
            continue;
        }
        let content = ev.get_str("content").unwrap_or("");
        s.push_str(&format!(
            "- seq={} id={} exit={:?} cwd={} truncated={} artifacts=({},{}) content:\n{}\n",
            ev.seq,
            ev.get_str("tool_call_id").unwrap_or(""),
            ev.get_str("exit_code").unwrap_or(""),
            ev.get_str("cwd").unwrap_or(""),
            ev.get_str("truncated").unwrap_or(""),
            ev.get_str("stdout_artifact").unwrap_or(""),
            ev.get_str("stderr_artifact").unwrap_or(""),
            truncate_for_prompt(content, 2000)
        ));
        count += 1;
        if count >= 6 {
            break;
        }
    }
    if count == 0 {
        s.push_str("(none)\n");
    }
    s.push_str(&format!(
        "\nRecent tool results hash: {}\n",
        recent_tool_results_hash(&agent.session.events)
    ));
    s
}

fn truncate_for_prompt(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let end = floor_char_boundary(s, max_bytes);
    format!("{}… [truncated {} bytes]", &s[..end], s.len() - end)
}
