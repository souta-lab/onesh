use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;

use crate::compact::{
    compact, estimate_conversation_tokens, plan_for, CompactRequest, CompactionOutcome,
};
use crate::config::{Config, ResolvedModel};
use crate::paths::XdgPaths;
use crate::prompt::PROMPT_VERSION;
use crate::provider::{resolve_model, ChatMessage, ProviderClient, StreamEvent, ToolCall, Usage};
use crate::session::{reconstruct_messages_with_seqs, LogEvent, SessionLog};
use crate::shell::{Shell, ShellEnv, ShellResult};
use crate::util::{ensure_dir_mode, now_utc_rfc3339, sha256_hex};

type ToolOutput = (String, (Option<String>, Option<String>), bool);

#[derive(Clone, Debug)]
pub enum ProgressEvent {
    UserMessage(String),
    /// Live assistant content delta for the current request attempt.
    AssistantDelta {
        text: String,
    },
    /// Discard any buffered partial assistant text (request retry/start).
    AssistantReset,
    /// The current assistant response has finished streaming.
    AssistantEnd,
    ToolStart {
        command: String,
    },
    ToolEnd {
        exit_code: Option<i32>,
        duration_ms: u128,
        truncated: bool,
        artifact: Option<String>,
        note: Option<String>,
        summary: String,
    },
    Info(String),
    Compaction {
        trigger: String,
        pre_tokens: usize,
        post_tokens: usize,
        summary_calls: usize,
        summarized_groups: usize,
        kept_groups: usize,
    },
    Stats(StatsSnapshot),
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct StatsSnapshot {
    pub requests: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_hit_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_miss_tokens: Option<u64>,
    pub usage_missing_responses: usize,
    pub compactions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_duration_ms: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_gen_tps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StatsAccumulator {
    pub requests: usize,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_hit_tokens: Option<u64>,
    pub cache_miss_tokens: Option<u64>,
    pub usage_missing_responses: usize,
    pub compactions: usize,
    pub last_input_tokens: Option<u64>,
    pub last_output_tokens: Option<u64>,
    pub last_cache_hit_tokens: Option<u64>,
    pub last_cache_miss_tokens: Option<u64>,
    pub last_duration_ms: Option<u128>,
}

impl StatsAccumulator {
    pub fn from_events(events: &[LogEvent]) -> Self {
        let mut s = Self::default();
        for ev in events {
            if ev.kind == "compaction" {
                s.compactions += 1;
            }
            if ev.kind == "assistant" {
                s.requests += 1;
                let duration = ev.get_u64("duration_ms").map(|v| v as u128);
                if let Some(duration) = duration {
                    s.last_duration_ms = Some(duration);
                }
                s.last_input_tokens = None;
                s.last_output_tokens = None;
                s.last_cache_hit_tokens = None;
                s.last_cache_miss_tokens = None;
                match ev.data.get("usage").filter(|v| !v.is_null()) {
                    Some(uval) => {
                        if let Ok(u) = serde_json::from_value::<Usage>(uval.clone()) {
                            add_opt(&mut s.input_tokens, u.input_tokens);
                            add_opt(&mut s.output_tokens, u.output_tokens);
                            add_opt(&mut s.cache_hit_tokens, u.cache_hit_tokens);
                            add_opt(&mut s.cache_miss_tokens, u.cache_miss_tokens);
                            s.last_input_tokens = u.input_tokens;
                            s.last_output_tokens = u.output_tokens;
                            s.last_cache_hit_tokens = u.cache_hit_tokens;
                            s.last_cache_miss_tokens = u.cache_miss_tokens;
                            if u.input_tokens.is_none() && u.output_tokens.is_none() {
                                s.usage_missing_responses += 1;
                            }
                        } else {
                            s.usage_missing_responses += 1;
                        }
                    }
                    None => {
                        s.usage_missing_responses += 1;
                    }
                }
            }
        }
        s
    }

    pub fn record_usage(&mut self, usage: Option<&Usage>, duration_ms: u128) {
        self.requests += 1;
        self.last_duration_ms = Some(duration_ms);
        match usage {
            Some(u) => {
                add_opt(&mut self.input_tokens, u.input_tokens);
                add_opt(&mut self.output_tokens, u.output_tokens);
                add_opt(&mut self.cache_hit_tokens, u.cache_hit_tokens);
                add_opt(&mut self.cache_miss_tokens, u.cache_miss_tokens);
                self.last_input_tokens = u.input_tokens;
                self.last_output_tokens = u.output_tokens;
                self.last_cache_hit_tokens = u.cache_hit_tokens;
                self.last_cache_miss_tokens = u.cache_miss_tokens;
                if u.input_tokens.is_none() && u.output_tokens.is_none() {
                    self.usage_missing_responses += 1;
                }
            }
            None => {
                self.last_input_tokens = None;
                self.last_output_tokens = None;
                self.last_cache_hit_tokens = None;
                self.last_cache_miss_tokens = None;
                self.usage_missing_responses += 1;
            }
        }
    }

    pub fn snapshot(&self, model: &ResolvedModel) -> StatsSnapshot {
        let last_gen_tps = match (self.last_output_tokens, self.last_duration_ms) {
            (Some(out), Some(ms)) if ms > 0 => Some(out as f64 / (ms as f64 / 1000.0)),
            _ => None,
        };
        let estimated_cost_usd = estimate_cost(model, self);
        StatsSnapshot {
            requests: self.requests,
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_hit_tokens: self.cache_hit_tokens,
            cache_miss_tokens: self.cache_miss_tokens,
            usage_missing_responses: self.usage_missing_responses,
            compactions: self.compactions,
            last_input_tokens: self.last_input_tokens,
            last_output_tokens: self.last_output_tokens,
            last_duration_ms: self.last_duration_ms,
            last_gen_tps,
            estimated_cost_usd,
        }
    }
}

fn add_opt(acc: &mut Option<u64>, val: Option<u64>) {
    if let Some(v) = val {
        *acc = Some(acc.unwrap_or(0).saturating_add(v));
    }
}

fn estimate_cost(model: &ResolvedModel, s: &StatsAccumulator) -> Option<f64> {
    let (input_cost, output_cost) = (model.input_cost?, model.output_cost?);
    if s.input_tokens.is_none() && s.output_tokens.is_none() {
        return None;
    }
    let input = s.input_tokens.unwrap_or(0) as f64;
    let output = s.output_tokens.unwrap_or(0) as f64;
    let hit = s.cache_hit_tokens.unwrap_or(0) as f64;
    let miss = match s.cache_miss_tokens {
        Some(m) => m as f64,
        None => (input - hit).max(0.0),
    };
    let cache_read = model.cache_read_cost.unwrap_or(input_cost);
    Some((miss * input_cost + hit * cache_read + output * output_cost) / 1_000_000.0)
}

pub struct AgentInit {
    pub paths: XdgPaths,
    pub config: Config,
    pub workspace_root: PathBuf,
    pub initial_cwd: Option<PathBuf>,
    pub model_ref: String,
    pub session: SessionLog,
    pub session_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub shared_tmp: PathBuf,
    pub depth: u32,
    pub extra_shell_env: Vec<(String, String)>,
    pub progress: Option<UnboundedSender<ProgressEvent>>,
    pub cancel_flag: Arc<AtomicBool>,
}

pub struct Agent {
    pub paths: XdgPaths,
    pub config: Config,
    pub workspace_root: PathBuf,
    pub session_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub shared_tmp: PathBuf,
    pub session: SessionLog,
    pub shell: Shell,
    pub client: ProviderClient,
    pub model: ResolvedModel,
    pub model_ref: String,
    pub messages: Vec<ChatMessage>,
    pub message_seqs: Vec<u64>,
    pub stats: StatsAccumulator,
    pub progress: Option<UnboundedSender<ProgressEvent>>,
    pub cancel_flag: Arc<AtomicBool>,
    pub depth: u32,
    pub goal_context: Option<String>,
    started: Instant,
}

#[derive(Debug, Clone)]
pub struct TurnOutcome {
    pub final_answer: String,
    pub requests_in_turn: usize,
    pub stats: StatsSnapshot,
}

impl Agent {
    pub async fn new(init: AgentInit) -> Result<Self> {
        ensure_dir_mode(&init.session_dir, 0o700)?;
        ensure_dir_mode(&init.paths.config, 0o700).ok();
        let model_ref = init.model_ref.clone();
        let mut model = resolve_model(&init.config, &init.paths, &model_ref).await?;
        if is_opencode_route(&model) {
            model
                .headers
                .entry("User-Agent".into())
                .or_insert_with(|| "onesh/0.1.0".into());
            model
                .headers
                .entry("x-opencode-session".into())
                .or_insert_with(|| init.session.session_id.clone());
        }
        let client = ProviderClient::new(
            model.clone(),
            init.config.tools.max_retries,
            model.api_key_env.clone(),
        )
        .await?;

        let mut auth_deny: Vec<String> = Vec::new();
        for (pname, pcfg) in &init.config.providers {
            if let Some(env) = &pcfg.api_key_env {
                auth_deny.push(env.clone());
            }
            let default_env = crate::config::default_api_key_env(pname);
            auth_deny.push(default_env);
        }
        if let Some(env) = &model.api_key_env {
            auth_deny.push(env.clone());
        }
        if let Some(search) = &init.config.search {
            if let Some(env) = &search.api_key_env {
                auth_deny.push(env.clone());
            }
        }
        auth_deny.push("OPENCODE_API_KEY".into());

        let mut extra_env = init.extra_shell_env.clone();
        if !has_key(&extra_env, "ONESH_MODEL") {
            extra_env.push(("ONESH_MODEL".into(), model.full_id.clone()));
        }
        if !has_key(&extra_env, "ONESH_IS_CHILD") {
            extra_env.push(("ONESH_IS_CHILD".into(), "0".into()));
        }
        if !has_key(&extra_env, "ONESH_SLOT_CONCURRENCY") {
            extra_env.push((
                "ONESH_SLOT_CONCURRENCY".into(),
                init.config.agent.concurrency.to_string(),
            ));
        }
        if !has_key(&extra_env, "ONESH_EXE") {
            if let Ok(exe) = std::env::current_exe() {
                extra_env.push(("ONESH_EXE".into(), exe.to_string_lossy().into_owned()));
            }
        }

        let shell_env = ShellEnv {
            workspace_root: init.workspace_root.clone(),
            session_id: init.session.session_id.clone(),
            session_dir: init.session_dir.clone(),
            depth: init.depth,
            tmpdir: init.shared_tmp.clone(),
            bin_dir: Some(init.bin_dir.clone()),
            auth_env_deny: auth_deny,
            extra_env,
        };
        let shell = Shell::new(shell_env, init.initial_cwd.as_deref())?;

        let (messages, message_seqs) = reconstruct_messages_with_seqs(&init.session.events);
        let stats = StatsAccumulator::from_events(&init.session.events);
        let mut agent = Self {
            paths: init.paths,
            config: init.config,
            workspace_root: init.workspace_root,
            session_dir: init.session_dir,
            bin_dir: init.bin_dir,
            shared_tmp: init.shared_tmp,
            session: init.session,
            shell,
            client,
            model,
            model_ref,
            messages,
            message_seqs,
            stats,
            progress: init.progress,
            cancel_flag: init.cancel_flag,
            depth: init.depth,
            goal_context: None,
            started: Instant::now(),
        };
        if agent.session.events.is_empty() {
            agent.session.append(
                "session",
                json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "prompt_version": PROMPT_VERSION,
                    "workspace_root": agent.workspace_root.to_string_lossy(),
                    "model": agent.model.full_id,
                }),
            )?;
        }
        Ok(agent)
    }

    pub fn emit(&self, ev: ProgressEvent) {
        if let Some(tx) = &self.progress {
            let _ = tx.send(ev);
        }
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        self.stats.snapshot(&self.model)
    }

    pub fn emit_stats(&self) {
        self.emit(ProgressEvent::Stats(self.snapshot()));
    }

    pub fn set_progress(&mut self, tx: Option<UnboundedSender<ProgressEvent>>) {
        self.progress = tx;
    }

    pub fn session_id(&self) -> &str {
        &self.session.session_id
    }

    /// Execute one user turn to completion (all tool calls until a final answer).
    pub async fn run_turn(&mut self, user_input: Option<&str>) -> Result<TurnOutcome> {
        if let Some(input) = user_input {
            self.append_user_message(input, "user", true)?;
            self.emit(ProgressEvent::UserMessage(input.to_string()));
        }
        let mut requests_in_turn = 0usize;
        loop {
            if self.cancel_flag.load(Ordering::SeqCst) {
                return Err(anyhow!("interrupted by user"));
            }
            self.maybe_auto_compact().await?;
            requests_in_turn += 1;
            let resp = self.request_with_compaction_retry().await?;
            let duration_ms = resp.1;
            let resp = resp.0;

            let usage = resp.usage.clone();
            self.stats.record_usage(usage.as_ref(), duration_ms);
            let assistant_content = resp.message.content.clone();
            let tool_calls = resp.message.tool_calls.clone();
            let tool_calls_json = tool_calls
                .as_ref()
                .map(|tcs| serde_json::to_value(tcs).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);
            let ev = self.session.append(
                "assistant",
                json!({
                    "content": assistant_content.clone().unwrap_or_default(),
                    "reasoning_content": resp.message.reasoning_content.clone(),
                    "tool_calls": tool_calls_json,
                    "usage": usage,
                    "finish_reason": resp.finish_reason,
                    "streamed_chunks": resp.streamed_chunks,
                    "duration_ms": duration_ms as u64,
                }),
            )?;
            let assistant_seq = ev.seq;
            self.messages.push(resp.message.clone());
            self.message_seqs.push(assistant_seq);
            self.emit_stats();

            let Some(calls) = tool_calls.filter(|c| !c.is_empty()) else {
                let final_answer = assistant_content.unwrap_or_default();
                return Ok(TurnOutcome {
                    final_answer,
                    requests_in_turn,
                    stats: self.snapshot(),
                });
            };

            for call in calls {
                if self.cancel_flag.load(Ordering::SeqCst) {
                    return Err(anyhow!("interrupted by user"));
                }
                self.execute_tool_call(&call).await?;
            }
        }
    }

    /// Append a user message that is part of the conversation (goal init/followup).
    pub fn add_user_message_logged(
        &mut self,
        content: &str,
        source: &str,
        replay: bool,
    ) -> Result<u64> {
        let seq = self.append_user_message(content, source, replay)?;
        self.emit(ProgressEvent::UserMessage(content.to_string()));
        Ok(seq)
    }

    /// Explicit model switch boundary (recorded in the append-only log).
    pub async fn switch_model(&mut self, model_ref: &str) -> Result<()> {
        let mut model = resolve_model(&self.config, &self.paths, model_ref).await?;
        if is_opencode_route(&model) {
            model
                .headers
                .entry("User-Agent".into())
                .or_insert_with(|| "onesh/0.1.0".into());
            model
                .headers
                .entry("x-opencode-session".into())
                .or_insert_with(|| self.session.session_id.clone());
        }
        let client = ProviderClient::new(
            model.clone(),
            self.config.tools.max_retries,
            model.api_key_env.clone(),
        )
        .await?;
        let from = self.model.full_id.clone();
        let to = model.full_id.clone();
        self.session.append(
            "model_switch",
            json!({
                "from": from,
                "to": to,
                "boundary": true,
                "model": model.full_id,
            }),
        )?;
        self.model = model;
        self.model_ref = to.clone();
        self.client = client;
        self.emit(ProgressEvent::Info(format!(
            "model switched: {from} -> {to}"
        )));
        self.emit_stats();
        Ok(())
    }

    fn compute_auth_deny(&self) -> Vec<String> {
        let mut auth_deny: Vec<String> = Vec::new();
        for (pname, pcfg) in &self.config.providers {
            if let Some(env) = &pcfg.api_key_env {
                auth_deny.push(env.clone());
            }
            auth_deny.push(crate::config::default_api_key_env(pname));
        }
        if let Some(env) = &self.model.api_key_env {
            auth_deny.push(env.clone());
        }
        if let Some(search) = &self.config.search {
            if let Some(env) = &search.api_key_env {
                auth_deny.push(env.clone());
            }
        }
        auth_deny.push("OPENCODE_API_KEY".into());
        auth_deny
    }

    fn build_shell_env(
        &self,
        session_id: &str,
        session_dir: &Path,
        extra_shell_env: &[(String, String)],
    ) -> ShellEnv {
        let mut extra_env = extra_shell_env.to_vec();
        if !has_key(&extra_env, "ONESH_MODEL") {
            extra_env.push(("ONESH_MODEL".into(), self.model.full_id.clone()));
        }
        if !has_key(&extra_env, "ONESH_IS_CHILD") {
            extra_env.push(("ONESH_IS_CHILD".into(), "0".into()));
        }
        if !has_key(&extra_env, "ONESH_SLOT_CONCURRENCY") {
            extra_env.push((
                "ONESH_SLOT_CONCURRENCY".into(),
                self.config.agent.concurrency.to_string(),
            ));
        }
        if !has_key(&extra_env, "ONESH_EXE") {
            if let Ok(exe) = std::env::current_exe() {
                extra_env.push(("ONESH_EXE".into(), exe.to_string_lossy().into_owned()));
            }
        }
        ShellEnv {
            workspace_root: self.workspace_root.clone(),
            session_id: session_id.to_string(),
            session_dir: session_dir.to_path_buf(),
            depth: self.depth,
            tmpdir: self.shared_tmp.clone(),
            bin_dir: Some(self.bin_dir.clone()),
            auth_env_deny: self.compute_auth_deny(),
            extra_env,
        }
    }

    /// Replace the active session (used by `/new`, `/resume`). Recreates the
    /// persistent shell from the restored/last known working directory.
    pub async fn replace_session(
        &mut self,
        mut session: SessionLog,
        session_dir: PathBuf,
        initial_cwd: Option<&Path>,
        extra_shell_env: &[(String, String)],
    ) -> Result<()> {
        ensure_dir_mode(&session_dir, 0o700)?;
        let resumed_existing = !session.events.is_empty();
        let shell_env = self.build_shell_env(&session.session_id, &session_dir, extra_shell_env);
        let new_shell = Shell::new(shell_env, initial_cwd)?;
        if !resumed_existing {
            session.append(
                "session",
                json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "prompt_version": PROMPT_VERSION,
                    "workspace_root": self.workspace_root.to_string_lossy(),
                    "model": self.model.full_id,
                }),
            )?;
        } else {
            session.append(
                "resume",
                json!({
                    "cwd": new_shell.last_cwd().to_string_lossy(),
                    "workspace_root": self.workspace_root.to_string_lossy(),
                    "model": self.model.full_id,
                }),
            )?;
        }
        let (messages, message_seqs) = reconstruct_messages_with_seqs(&session.events);
        let stats = StatsAccumulator::from_events(&session.events);
        self.session = session;
        self.session_dir = session_dir;
        self.shell = new_shell;
        self.messages = messages;
        self.message_seqs = message_seqs;
        self.stats = stats;
        self.goal_context = None;
        self.emit_stats();
        Ok(())
    }

    fn append_user_message(&mut self, content: &str, source: &str, replay: bool) -> Result<u64> {
        let ev = self.session.append(
            "user",
            json!({
                "content": content,
                "source": source,
                "replay": replay,
            }),
        )?;
        let seq = ev.seq;
        self.messages.push(ChatMessage::user(content));
        self.message_seqs.push(seq);
        Ok(seq)
    }

    /// Append a user message for goal follow-up (replayed on resume).
    pub fn append_goal_followup(&mut self, content: &str) -> Result<u64> {
        let seq = self.append_user_message(content, "goal_missing", true)?;
        self.emit(ProgressEvent::UserMessage(content.to_string()));
        Ok(seq)
    }

    async fn request_with_compaction_retry(
        &mut self,
    ) -> Result<(crate::provider::ChatResponse, u128)> {
        let mut context_retries = 0usize;
        loop {
            let started = Instant::now();
            let progress = self.progress.clone();
            let on_event = move |ev: StreamEvent| {
                if let Some(tx) = &progress {
                    let pe = match ev {
                        StreamEvent::Reset => ProgressEvent::AssistantReset,
                        StreamEvent::Delta(text) => ProgressEvent::AssistantDelta { text },
                    };
                    let _ = tx.send(pe);
                }
            };
            let result = self
                .client
                .chat_fixed_streaming(&self.messages, &on_event)
                .await;
            match result {
                Ok(resp) => {
                    self.emit(ProgressEvent::AssistantEnd);
                    return Ok((resp, started.elapsed().as_millis()));
                }
                Err(e) if e.is_context_length() && context_retries < 2 => {
                    context_retries += 1;
                    // On context-length failure keep only the newest indivisible
                    // group and summarize everything older (split as needed).
                    let _plan = plan_for(self.model.context_limit, &self.config.compact);
                    let keep_override = 0;
                    self.emit(ProgressEvent::Info(format!(
                        "context length exceeded; compacting (retry {context_retries}) and retrying the API request only"
                    )));
                    self.append_notice(&format!(
                        "context length exceeded; compaction retry {context_retries}"
                    ))?;
                    let outcome = compact(CompactRequest {
                        client: &self.client,
                        log: &mut self.session,
                        messages: &self.messages,
                        message_seqs: &self.message_seqs,
                        context_limit: self.model.context_limit,
                        cfg: &self.config.compact,
                        trigger: "context_error",
                        keep_recent_override: Some(keep_override),
                        goal_context: self.goal_context.as_deref(),
                        workspace_root: &self.workspace_root,
                    })
                    .await;
                    match outcome {
                        Ok(out) => {
                            self.apply_compaction(out);
                        }
                        Err(ce) => {
                            return Err(anyhow!(
                                "provider context length exceeded and compaction failed: {ce}; history saved in {}",
                                self.session
                                    .path
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_else(|| "<ephemeral>".into())
                            ));
                        }
                    }
                }
                Err(e) => {
                    self.emit(ProgressEvent::AssistantEnd);
                    return Err(anyhow!(
                        "{e}; history saved in {}",
                        self.session
                            .path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "<ephemeral>".into())
                    ));
                }
            }
        }
    }

    fn append_notice(&mut self, text: &str) -> Result<()> {
        self.session
            .append("notice", json!({"text": text, "ts": now_utc_rfc3339()}))?;
        Ok(())
    }

    async fn maybe_auto_compact(&mut self) -> Result<()> {
        if self.config.compact.strategy == "native" {
            // Native is never auto-enabled without a verified route.
        }
        let plan = plan_for(self.model.context_limit, &self.config.compact);
        let est = estimate_conversation_tokens(&self.messages);
        if est < plan.threshold {
            return Ok(());
        }
        if self.messages.len() < 2 {
            return Ok(());
        }
        let outcome = compact(CompactRequest {
            client: &self.client,
            log: &mut self.session,
            messages: &self.messages,
            message_seqs: &self.message_seqs,
            context_limit: self.model.context_limit,
            cfg: &self.config.compact,
            trigger: "auto",
            keep_recent_override: None,
            goal_context: self.goal_context.as_deref(),
            workspace_root: &self.workspace_root,
        })
        .await?;
        self.apply_compaction(outcome);
        Ok(())
    }

    fn apply_compaction(&mut self, out: CompactionOutcome) {
        let trigger = self
            .session
            .events
            .last()
            .and_then(|e| e.get_str("trigger"))
            .unwrap_or("unknown")
            .to_string();
        let summary_calls = self
            .session
            .events
            .last()
            .and_then(|e| e.get_u64("summary_calls"))
            .unwrap_or(0) as usize;
        self.messages = out.messages;
        self.message_seqs = out.message_seqs;
        self.stats.compactions += 1;
        self.emit(ProgressEvent::Compaction {
            trigger,
            pre_tokens: out.pre_tokens,
            post_tokens: out.post_tokens,
            summary_calls,
            summarized_groups: out.summarized_groups,
            kept_groups: out.kept_groups,
        });
        self.emit_stats();
    }

    /// Manual compaction (user-only `/compact`).
    pub async fn compact_manual(&mut self) -> Result<CompactionOutcome> {
        let outcome = compact(CompactRequest {
            client: &self.client,
            log: &mut self.session,
            messages: &self.messages,
            message_seqs: &self.message_seqs,
            context_limit: self.model.context_limit,
            cfg: &self.config.compact,
            trigger: "manual",
            // Manual /compact summarizes everything older than the newest
            // indivisible message group, even if it fits keep_recent_tokens.
            keep_recent_override: Some(0),
            goal_context: self.goal_context.as_deref(),
            workspace_root: &self.workspace_root,
        })
        .await?;
        self.apply_compaction(CompactionOutcome {
            messages: outcome.messages.clone(),
            message_seqs: outcome.message_seqs.clone(),
            summary: outcome.summary.clone(),
            kept_from_seq: outcome.kept_from_seq,
            pre_tokens: outcome.pre_tokens,
            post_tokens: outcome.post_tokens,
            summarized_groups: outcome.summarized_groups,
            kept_groups: outcome.kept_groups,
            summary_calls: outcome.summary_calls,
        });
        Ok(outcome)
    }

    async fn execute_tool_call(&mut self, call: &ToolCall) -> Result<()> {
        let command_preview = preview_one_line(&call.function.arguments, 160);
        self.emit(ProgressEvent::ToolStart {
            command: command_preview.clone(),
        });

        if call.function.name != crate::prompt::TOOL_NAME {
            let content = format!(
                "error: unknown tool '{}'; only '{}' is available",
                call.function.name,
                crate::prompt::TOOL_NAME
            );
            self.record_simple_tool_result(call, &content, None, None)?;
            self.emit(ProgressEvent::ToolEnd {
                exit_code: None,
                duration_ms: 0,
                truncated: false,
                artifact: None,
                note: Some(content.clone()),
                summary: content,
            });
            return Ok(());
        }
        let parsed: Result<Value, _> = serde_json::from_str(&call.function.arguments);
        let command = match parsed {
            Ok(v) => match v.get("command").and_then(|c| c.as_str()) {
                Some(c) => c.to_string(),
                None => {
                    let content =
                        "error: bash tool arguments must be a JSON object with string field 'command'"
                            .to_string();
                    self.record_simple_tool_result(call, &content, None, None)?;
                    self.emit(ProgressEvent::ToolEnd {
                        exit_code: None,
                        duration_ms: 0,
                        truncated: false,
                        artifact: None,
                        note: Some(content.clone()),
                        summary: content,
                    });
                    return Ok(());
                }
            },
            Err(e) => {
                let content = format!("error: invalid JSON in bash tool arguments: {e}");
                self.record_simple_tool_result(call, &content, None, None)?;
                self.emit(ProgressEvent::ToolEnd {
                    exit_code: None,
                    duration_ms: 0,
                    truncated: false,
                    artifact: None,
                    note: Some(content.clone()),
                    summary: content,
                });
                return Ok(());
            }
        };
        let parsed_timeout = match serde_json::from_str::<Value>(&call.function.arguments) {
            Ok(v) => match v.get("timeout_s") {
                None | Some(Value::Null) => None,
                Some(Value::Number(n)) => match n.as_u64() {
                    Some(v) if (1..=86400).contains(&v) => Some(Duration::from_secs(v)),
                    _ => {
                        let content =
                            "error: timeout_s must be an integer between 1 and 86400 seconds"
                                .to_string();
                        self.record_simple_tool_result(call, &content, None, None)?;
                        self.emit(ProgressEvent::ToolEnd {
                            exit_code: None,
                            duration_ms: 0,
                            truncated: false,
                            artifact: None,
                            note: Some(content.clone()),
                            summary: content,
                        });
                        return Ok(());
                    }
                },
                Some(_) => {
                    let content = "error: timeout_s must be an integer between 1 and 86400 seconds"
                        .to_string();
                    self.record_simple_tool_result(call, &content, None, None)?;
                    self.emit(ProgressEvent::ToolEnd {
                        exit_code: None,
                        duration_ms: 0,
                        truncated: false,
                        artifact: None,
                        note: Some(content.clone()),
                        summary: content,
                    });
                    return Ok(());
                }
            },
            Err(_) => None,
        };

        let timeout = parsed_timeout.or_else(|| {
            if self.config.tools.command_timeout_secs > 0 {
                Some(Duration::from_secs(self.config.tools.command_timeout_secs))
            } else {
                None
            }
        });
        let exec = self.shell.execute(&command, timeout).await;
        let shell_res = match exec {
            Ok(r) => r,
            Err(e) => {
                let content = format!("error: failed to execute command in persistent shell: {e}");
                self.record_simple_tool_result(call, &content, None, None)?;
                self.emit(ProgressEvent::ToolEnd {
                    exit_code: None,
                    duration_ms: 0,
                    truncated: false,
                    artifact: None,
                    note: Some(content.clone()),
                    summary: content,
                });
                return Ok(());
            }
        };

        let next_seq = self.session.next_seq();
        let (raw_content, artifacts, truncated) = self.format_tool_output(next_seq, &shell_res)?;
        let content = self.with_status_meter(raw_content.clone());
        let stdout_bytes = shell_res.stdout.bytes;
        let stderr_bytes = shell_res.stderr.bytes;
        let exit_code = shell_res.exit_code;
        let cwd = shell_res.cwd.clone();
        let duration_ms = shell_res.duration_ms;
        let cancelled = shell_res.cancelled;
        let timed_out = shell_res.timed_out;
        let state_lost = shell_res.state_lost;
        let error = shell_res.error.clone();
        let result_ev = self.session.append(
            "tool_result",
            json!({
                "tool_call_id": call.id,
                "name": call.function.name,
                "content": content,
                "exit_code": exit_code,
                "cwd": cwd.to_string_lossy(),
                "stdout_bytes": stdout_bytes,
                "stderr_bytes": stderr_bytes,
                "stdout_artifact": artifacts.0,
                "stderr_artifact": artifacts.1,
                "truncated": truncated,
                "duration_ms": duration_ms as u64,
                "cancelled": cancelled,
                "timed_out": timed_out,
                "state_lost": state_lost,
                "error": error,
            }),
        )?;
        let seq = result_ev.seq;
        if state_lost {
            self.session.append(
                "shell_state",
                json!({
                    "lost": true,
                    "reason": error.clone().unwrap_or_else(|| "shell exited".into()),
                    "cwd": cwd.to_string_lossy(),
                }),
            )?;
        }
        self.messages
            .push(ChatMessage::tool(call.id.clone(), content.clone()));
        self.message_seqs.push(seq);
        shell_res.cleanup();
        let note = if state_lost {
            Some("shell exited; state lost (will restart on next command)".to_string())
        } else if timed_out {
            Some("timed out".to_string())
        } else if cancelled {
            Some("cancelled".to_string())
        } else {
            None
        };
        let artifact = artifacts.0.clone().or(artifacts.1.clone());
        self.emit(ProgressEvent::ToolEnd {
            exit_code,
            duration_ms,
            truncated,
            artifact,
            note,
            summary: preview_one_line(&raw_content, 240),
        });
        Ok(())
    }

    fn record_simple_tool_result(
        &mut self,
        call: &ToolCall,
        content: &str,
        exit_code: Option<i32>,
        cwd: Option<&Path>,
    ) -> Result<()> {
        let cwd_str = cwd
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.shell.last_cwd().to_string_lossy().into_owned());
        let ev = self.session.append(
            "tool_result",
            json!({
                "tool_call_id": call.id,
                "name": call.function.name,
                "content": content,
                "exit_code": exit_code,
                "cwd": cwd_str,
                "stdout_bytes": 0,
                "stderr_bytes": 0,
                "truncated": false,
                "duration_ms": 0,
                "cancelled": false,
                "timed_out": false,
                "state_lost": false,
            }),
        )?;
        let seq = ev.seq;
        let content = self.with_status_meter(content.to_string());
        self.messages
            .push(ChatMessage::tool(call.id.clone(), content));
        self.message_seqs.push(seq);
        Ok(())
    }

    fn with_status_meter(&self, content: String) -> String {
        if !self.config.tools.status_meter {
            return content;
        }
        let input = self.stats.input_tokens.unwrap_or(0);
        let output = self.stats.output_tokens.unwrap_or(0);
        let hit = self.stats.cache_hit_tokens.unwrap_or(0);
        let miss = self.stats.cache_miss_tokens.unwrap_or(0);
        let denom = hit + miss;
        let pct = if denom > 0 {
            (hit as f64 * 100.0 / denom as f64).round() as u64
        } else {
            0
        };
        let ctx = self.stats.last_input_tokens.unwrap_or(0);
        let limit = self.model.context_limit;
        let cost = match self.stats.snapshot(&self.model).estimated_cost_usd {
            Some(c) => format!("${c:.4}"),
            None => "$?".into(),
        };
        let secs = self.started.elapsed().as_secs_f64();
        let last_hit = self.stats.last_cache_hit_tokens.unwrap_or(0);
        let last_miss = self.stats.last_cache_miss_tokens.unwrap_or(0);
        let mut out = content;
        if !out.ends_with('\n') && !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!(
            "[m] t{} ctx {}/{} (r{} u{}) tot {}/{} (hit {}%) {} {:.1}s",
            self.stats.requests, ctx, limit, last_hit, last_miss, input, output, pct, cost, secs
        ));
        out
    }

    fn format_tool_output(&self, seq: u64, res: &ShellResult) -> Result<ToolOutput> {
        let max = self.config.tools.max_output_bytes.max(1024);
        let artifacts_dir = self.paths.artifacts_dir(&self.session.session_id);
        ensure_dir_mode(&artifacts_dir, 0o700)?;
        let mut truncated = false;
        let stdout_path = artifacts_dir.join(format!("{:06}-stdout.txt", seq));
        let stderr_path = artifacts_dir.join(format!("{:06}-stderr.txt", seq));
        let (stdout_preview, _stdout_trunc, stdout_artifact) =
            prepare_stream(&res.stdout, &stdout_path, max, "stdout", &mut truncated)?;
        let (stderr_preview, _stderr_trunc, stderr_artifact) =
            prepare_stream(&res.stderr, &stderr_path, max, "stderr", &mut truncated)?;
        let mut content = String::new();
        if !stdout_preview.is_empty() {
            content.push_str(&stdout_preview);
            if !stdout_preview.ends_with('\n') {
                content.push('\n');
            }
        }
        if !stderr_preview.is_empty() {
            content.push_str(&stderr_preview);
            if !stderr_preview.ends_with('\n') {
                content.push('\n');
            }
        }
        if res.cancelled {
            content.push_str("note: command cancelled by interrupt\n");
        }
        if res.timed_out {
            content.push_str("note: command timed out\n");
        }
        if let Some(err) = &res.error {
            content.push_str(&format!("error: {err}\n"));
        }
        match res.exit_code {
            Some(0) => {}
            Some(code) => content.push_str(&format!("exit_code: {code}\n")),
            None => content.push_str("exit_code: none (shell exited)\n"),
        }
        if content.is_empty() {
            content.push_str("(no output)\n");
        }
        let artifacts = (
            stdout_artifact.map(|p| p.to_string_lossy().into_owned()),
            stderr_artifact.map(|p| p.to_string_lossy().into_owned()),
        );
        Ok((content, artifacts, truncated))
    }

    /// Create a ProviderClient for the judge (independent conversation).
    pub async fn judge_client(&self, judge_spec: &str, attempt: u32) -> Result<ProviderClient> {
        let spec = if judge_spec.trim().is_empty() || judge_spec == "inherit" {
            self.model.full_id.clone()
        } else {
            judge_spec.to_string()
        };
        let mut model = resolve_model(&self.config, &self.paths, &spec).await?;
        if is_opencode_route(&model) {
            model
                .headers
                .entry("User-Agent".into())
                .or_insert_with(|| "onesh/0.1.0".into());
            model.headers.insert(
                "x-opencode-session".into(),
                format!("{}-judge-{}", self.session.session_id, attempt),
            );
        }
        ProviderClient::new(model, self.config.tools.max_retries, None)
            .await
            .map_err(|e| anyhow!("{e}"))
    }
}

fn has_key(extra: &[(String, String)], key: &str) -> bool {
    extra.iter().any(|(k, _)| k == key)
}

fn is_opencode_route(model: &ResolvedModel) -> bool {
    model.provider == "opencode-go"
        || model.base_url.contains("opencode.ai/inference/go")
        || model.headers.contains_key("x-opencode-session")
}

fn prepare_stream(
    out: &crate::shell::OutputRef,
    artifact_path: &Path,
    max: usize,
    label: &str,
    truncated_flag: &mut bool,
) -> Result<(String, bool, Option<PathBuf>)> {
    if out.bytes > max as u64 {
        *truncated_flag = true;
        out.move_to(artifact_path)?;
        let _ = fs::set_permissions(artifact_path, fs::Permissions::from_mode(0o600));
        let total = out.bytes;
        let head_len = (max / 2) as u64;
        let tail_len = max as u64 - head_len;
        let mut file = fs::File::open(artifact_path)?;
        use std::io::{Read, Seek, SeekFrom};
        let mut head = vec![0u8; head_len as usize];
        let n = file.read(&mut head)?;
        head.truncate(n);
        let head = String::from_utf8_lossy(&head).into_owned();
        let mut tail = Vec::new();
        if total > tail_len {
            file.seek(SeekFrom::End(-(tail_len as i64)))?;
            file.read_to_end(&mut tail)?;
        }
        let tail = String::from_utf8_lossy(&tail).into_owned();
        let omitted = total.saturating_sub(head_len + tail.len() as u64);
        let preview = format!(
            "{head}\n[... {omitted} bytes of {label} omitted; full output saved to {} ...]\n{tail}",
            artifact_path.display()
        );
        Ok((preview, true, Some(artifact_path.to_path_buf())))
    } else {
        let text = out.read_text(max as u64 + 1)?;
        Ok((text, false, None))
    }
}

fn preview_one_line(s: &str, max_chars: usize) -> String {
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

/// Stable hash helper for verification evidence.
pub fn hash_text(s: &str) -> String {
    sha256_hex(s.as_bytes())
}
