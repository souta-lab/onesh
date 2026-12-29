//! P0 live API verification against OpenCode Go (official endpoint only).
//!
//! Gated: runs only when `ONESH_P0_LIVE=1` is set explicitly. Uses the existing
//! `OPENCODE_API_KEY` from the environment; the key is never printed or written.
//! Default step count is 100 consecutive Bash tool calls (`ONESH_P0_STEPS` can
//! lower it for a smoke run).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::time::{Duration, Instant};

use onesh::config::ResolvedModel;
use onesh::provider::{ChatMessage, ProviderClient, Usage};
use onesh::shell::{Shell, ShellEnv};
use serde_json::json;
use tempfile::TempDir;

const OPENCODE_GO_BASE_URL: &str = "https://opencode.ai/inference/go/openai/v1";

fn live_model() -> ResolvedModel {
    let model = std::env::var("ONESH_P0_MODEL").unwrap_or_else(|_| "deepseek-v4.1-flash".into());
    let mut headers = BTreeMap::new();
    headers.insert("User-Agent".into(), "onesh/0.1.0".into());
    // Stable per-conversation session id for OpenCode Go routing/cache affinity.
    headers.insert(
        "x-opencode-session".into(),
        format!(
            "onesh-p0-{}-{}",
            std::process::id(),
            onesh::util::now_millis()
        ),
    );
    ResolvedModel {
        provider: "opencode-go".into(),
        model: model.clone(),
        full_id: format!("opencode-go/{model}"),
        base_url: OPENCODE_GO_BASE_URL.into(),
        api: "openai".into(),
        context_limit: 1_000_000,
        max_output: Some(384_000),
        input_cost: Some(0.15),
        output_cost: Some(0.60),
        cache_read_cost: Some(0.003),
        native_compaction: false,
        verified: false,
        reasoning: Some(true),
        api_key_env: Some("OPENCODE_API_KEY".into()),
        auth: "api_key".into(),
        auth_command: None,
        headers,
        send_reasoning_content: true,
        reasoning_effort: None,
        thinking: None,
        max_tokens: None,
    }
}

#[tokio::test]
async fn p0_live_opencode_go_consecutive_bash_calls() {
    if std::env::var("ONESH_P0_LIVE").ok().as_deref() != Some("1") {
        eprintln!("skipped: set ONESH_P0_LIVE=1 to run live OpenCode Go P0 verification");
        return;
    }
    if std::env::var("OPENCODE_API_KEY")
        .map(|v| v.trim().is_empty())
        .unwrap_or(true)
    {
        panic!("OPENCODE_API_KEY is not set; cannot run live P0 verification");
    }
    let steps: usize = std::env::var("ONESH_P0_STEPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(100);

    // Only ever send to the official OpenCode Go endpoint.
    let model = live_model();
    assert_eq!(model.base_url, OPENCODE_GO_BASE_URL);

    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().join("workspace");
    let session_dir = tmp.path().join("session");
    let shared_tmp = tmp.path().join("shared-tmp");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&session_dir).unwrap();
    fs::create_dir_all(&shared_tmp).unwrap();
    let mut shell = Shell::new(
        ShellEnv {
            workspace_root: workspace.clone(),
            session_id: "p0-live".into(),
            session_dir,
            depth: 1,
            tmpdir: shared_tmp,
            bin_dir: None,
            auth_env_deny: vec!["OPENCODE_API_KEY".into()],
            extra_env: Vec::new(),
        },
        None,
    )
    .unwrap();

    let client = ProviderClient::new(model.clone(), 2, Some("OPENCODE_API_KEY".into()))
        .await
        .expect("provider client");

    let prompt = format!(
        "You must call the bash tool exactly {steps} times in sequence. \
         For each call i from 1 to {steps}, execute exactly `echo step-i`. \
         Make one bash call per assistant turn and wait for the tool result before the next call. \
         After all {steps} calls have been executed, reply with a one-line final confirmation and do not call the tool again. \
         Do not execute any other commands."
    );
    let mut messages = vec![ChatMessage::user(prompt)];

    let started = Instant::now();
    let mut request_count = 0usize;
    let mut tool_calls_total = 0usize;
    let mut ids: HashSet<String> = HashSet::new();
    let mut usage_total = Usage::default();
    let mut cache_reported = 0usize;
    let mut cache_missing = 0usize;
    let mut total_chunks = 0usize;
    #[allow(unused_assignments)]
    let mut final_answer = String::new();
    let mut early_stop_reminders = 0usize;

    loop {
        if request_count > steps * 2 + 20 {
            panic!(
                "too many API requests ({request_count}); model did not converge (tool_calls={tool_calls_total})"
            );
        }
        let resp = client
            .chat_fixed(&messages)
            .await
            .unwrap_or_else(|e| panic!("API request {request_count} failed: {e}"));
        request_count += 1;
        total_chunks += resp.streamed_chunks;
        if let Some(u) = resp.usage.as_ref() {
            if u.cache_hit_tokens.is_some() || u.cache_miss_tokens.is_some() {
                cache_reported += 1;
            } else {
                cache_missing += 1;
            }
            usage_total.accumulate(u);
            eprintln!(
                "request={request_count} tool_calls={tool_calls_total} chunks={} input={:?} output={:?} hit={:?} miss={:?}",
                resp.streamed_chunks,
                u.input_tokens,
                u.output_tokens,
                u.cache_hit_tokens,
                u.cache_miss_tokens
            );
        } else {
            cache_missing += 1;
            eprintln!(
                "request={request_count} tool_calls={tool_calls_total} chunks={} usage=<missing>",
                resp.streamed_chunks
            );
        }

        let calls = resp.message.tool_calls.clone().unwrap_or_default();
        if calls.is_empty() {
            let content = resp.message.content.clone().unwrap_or_default();
            if tool_calls_total >= steps {
                final_answer = content;
                break;
            }
            early_stop_reminders += 1;
            if early_stop_reminders > 3 {
                panic!(
                    "model stopped early after {tool_calls_total}/{steps} tool calls; last content: {content:?}"
                );
            }
            messages.push(resp.message.clone());
            messages.push(ChatMessage::user(format!(
                "You have executed {tool_calls_total} of {steps} bash calls. Continue with the remaining calls, one per turn, then finish."
            )));
            continue;
        }

        messages.push(resp.message.clone());
        for call in &calls {
            if !ids.insert(call.id.clone()) {
                panic!("duplicate tool_call id across session: {}", call.id);
            }
            if call.function.name != "bash" {
                panic!("unexpected tool name: {}", call.function.name);
            }
            let args: serde_json::Value = serde_json::from_str(&call.function.arguments)
                .unwrap_or_else(|e| {
                    panic!(
                        "invalid tool arguments JSON for {}: {e}; raw={:?}",
                        call.id, call.function.arguments
                    )
                });
            let command = args
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| panic!("missing command argument for {}", call.id));
            tool_calls_total += 1;
            let shell_res = shell
                .execute(command, Some(Duration::from_secs(30)))
                .await
                .unwrap_or_else(|e| panic!("shell execution failed: {e}"));
            let stdout = shell_res.stdout.read_text(1_000_000).unwrap();
            let stderr = shell_res.stderr.read_text(1_000_000).unwrap();
            let exit_code = shell_res.exit_code;
            let result = format!(
                "exit_code: {:?}\ncwd: {}\nstdout:\n{}\nstderr:\n{}",
                exit_code,
                shell_res.cwd.display(),
                stdout,
                stderr
            );
            shell_res.cleanup();
            if exit_code != Some(0) {
                panic!(
                    "bash command failed on call {tool_calls_total}: {command:?} exit={exit_code:?} stderr={stderr:?}"
                );
            }
            messages.push(ChatMessage::tool(call.id.clone(), result));
        }

        if tool_calls_total > steps {
            panic!("model executed {tool_calls_total} tool calls, expected exactly {steps}");
        }
    }

    let elapsed = started.elapsed();
    assert_eq!(
        tool_calls_total, steps,
        "expected {steps} bash tool calls, got {tool_calls_total}"
    );
    assert_eq!(ids.len(), steps, "tool call IDs must be unique");
    assert!(
        !final_answer.trim().is_empty(),
        "final answer must not be empty"
    );
    let hit = usage_total.cache_hit_tokens.unwrap_or(0);
    let miss = usage_total.cache_miss_tokens.unwrap_or(0);
    let hit_rate = if hit + miss > 0 {
        Some(hit as f64 / (hit + miss) as f64)
    } else {
        None
    };
    let output = usage_total.output_tokens.unwrap_or(0);
    let cost_est = model.input_cost.zip(model.output_cost).map(|(ic, oc)| {
        let cache_read = model.cache_read_cost.unwrap_or(ic);
        (miss as f64 * ic + hit as f64 * cache_read + output as f64 * oc) / 1_000_000.0
    });
    let metrics = json!({
        "provider": "opencode-go",
        "endpoint": OPENCODE_GO_BASE_URL,
        "model": model.model,
        "steps_requested": steps,
        "tool_calls": tool_calls_total,
        "unique_ids": ids.len(),
        "api_requests": request_count,
        "stream_chunks": total_chunks,
        "usage_reported_responses": cache_reported,
        "usage_missing_responses": cache_missing,
        "input_tokens": usage_total.input_tokens,
        "output_tokens": usage_total.output_tokens,
        "cache_hit_tokens": usage_total.cache_hit_tokens,
        "cache_miss_tokens": usage_total.cache_miss_tokens,
        "cache_hit_rate": hit_rate,
        "estimated_cost_usd": cost_est,
        "elapsed_seconds": elapsed.as_secs_f64(),
        "early_stop_reminders": early_stop_reminders,
        "final_answer": final_answer,
        "cache_stats_reported": cache_reported > 0,
    });
    if let Ok(out) = std::env::var("ONESH_P0_OUT") {
        fs::write(&out, serde_json::to_string_pretty(&metrics).unwrap()).unwrap();
    }
    println!("{}", serde_json::to_string_pretty(&metrics).unwrap());
}
