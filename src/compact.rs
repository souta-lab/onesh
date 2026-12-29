//! Automatic/manual conversation compaction.
//!
//! Native compaction is only enabled for verified routes; none are enabled by
//! default in v0.1, so `auto` uses summary compaction. Summaries are committed
//! as new append-only log events; the original events stay intact.

use anyhow::{anyhow, Result};
use serde_json::json;

use crate::config::CompactConfig;
use crate::provider::{ChatMessage, ProviderClient};
use crate::session::SessionLog;

pub const COMPACT_SYSTEM_PROMPT: &str = "\
You are compacting an earlier part of a coding-agent conversation.
Produce a dense factual summary preserving: the active goal, applicable instructions/rules, \
files changed, unresolved issues, failed attempts, test/verification results, and output artifact paths.
Do not invent facts. Keep tool call/result relationships clear. Do not call tools. Respond with the summary only.";

#[derive(Clone, Debug)]
pub struct CompactionPlan {
    pub window: usize,
    pub reserve: usize,
    pub keep_recent: usize,
    pub threshold: usize,
    pub small_window: bool,
}

pub fn plan_for(window: usize, cfg: &CompactConfig) -> CompactionPlan {
    let small_window = window < cfg.reserve_tokens.saturating_mul(4);
    let reserve = if small_window {
        window / 4
    } else {
        cfg.reserve_tokens.min(window.saturating_sub(1))
    };
    let input_budget = window.saturating_sub(reserve);
    let threshold = (((window as f64) * cfg.threshold).floor() as usize)
        .min(window.saturating_sub(reserve))
        .max(1);
    let keep_recent = cfg.keep_recent_tokens.min(input_budget / 2);
    CompactionPlan {
        window,
        reserve,
        keep_recent,
        threshold,
        small_window,
    }
}

/// Heuristic token estimate (conservative for mixed ASCII/CJK): never used as a
/// replacement for provider-reported usage; clearly an estimate.
pub fn estimate_text_tokens(text: &str) -> usize {
    let mut ascii_bytes = 0usize;
    let mut non_ascii = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_bytes += 1;
        } else {
            non_ascii += 1;
        }
    }
    ascii_bytes.div_ceil(4) + non_ascii
}

pub fn estimate_message_tokens(m: &ChatMessage) -> usize {
    let mut total = 6usize;
    if let Some(c) = &m.content {
        total += estimate_text_tokens(c);
    }
    if let Some(r) = &m.reasoning_content {
        total += estimate_text_tokens(r);
    }
    if let Some(tcs) = &m.tool_calls {
        for tc in tcs {
            total += 8
                + estimate_text_tokens(&tc.function.name)
                + estimate_text_tokens(&tc.function.arguments);
        }
    }
    total
}

pub fn estimate_conversation_tokens(messages: &[ChatMessage]) -> usize {
    let overhead = crate::prompt::estimated_overhead_tokens();
    overhead + messages.iter().map(estimate_message_tokens).sum::<usize>()
}

/// Group message indices so an assistant tool-call message and its tool
/// results are never split by compaction.
pub fn group_messages(messages: &[ChatMessage]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut i = 0usize;
    while i < messages.len() {
        let m = &messages[i];
        if m.role == "assistant"
            && m.tool_calls
                .as_ref()
                .map(|t| !t.is_empty())
                .unwrap_or(false)
        {
            let mut group = vec![i];
            let ids: std::collections::HashSet<String> = m
                .tool_calls
                .as_ref()
                .unwrap()
                .iter()
                .map(|tc| tc.id.clone())
                .collect();
            let mut j = i + 1;
            while j < messages.len()
                && messages[j].role == "tool"
                && messages[j]
                    .tool_call_id
                    .as_ref()
                    .map(|id| ids.contains(id))
                    .unwrap_or(false)
            {
                group.push(j);
                j += 1;
            }
            groups.push(group);
            i = j;
        } else {
            groups.push(vec![i]);
            i += 1;
        }
    }
    groups
}

fn group_tokens(messages: &[ChatMessage], group: &[usize]) -> usize {
    group
        .iter()
        .map(|i| estimate_message_tokens(&messages[*i]))
        .sum()
}

pub struct CompactionOutcome {
    pub messages: Vec<ChatMessage>,
    pub message_seqs: Vec<u64>,
    pub summary: String,
    pub kept_from_seq: u64,
    pub pre_tokens: usize,
    pub post_tokens: usize,
    pub summarized_groups: usize,
    pub kept_groups: usize,
    pub summary_calls: usize,
}

pub struct CompactRequest<'a> {
    pub client: &'a ProviderClient,
    pub log: &'a mut SessionLog,
    pub messages: &'a [ChatMessage],
    pub message_seqs: &'a [u64],
    pub context_limit: usize,
    pub cfg: &'a CompactConfig,
    pub trigger: &'a str,
    /// Optional override for how many tokens of recent history to keep.
    pub keep_recent_override: Option<usize>,
    pub goal_context: Option<&'a str>,
    pub workspace_root: &'a std::path::Path,
}

pub async fn compact(req: CompactRequest<'_>) -> Result<CompactionOutcome> {
    if req.cfg.strategy == "native" {
        return Err(anyhow!(
            "native compaction is not enabled: no provider/model route has passed native-compaction compatibility verification in v0.1; use strategy=\"auto\" or \"summary\""
        ));
    }
    if req.messages.len() != req.message_seqs.len() {
        return Err(anyhow!(
            "internal error: message/seq bookkeeping mismatch ({} vs {})",
            req.messages.len(),
            req.message_seqs.len()
        ));
    }
    let plan = plan_for(req.context_limit, req.cfg);
    let keep_budget = req
        .keep_recent_override
        .unwrap_or(plan.keep_recent)
        .min(plan.keep_recent.max(plan.window / 2));
    let pre_tokens = estimate_conversation_tokens(req.messages);
    let groups = group_messages(req.messages);
    if groups.len() <= 1 {
        return Err(anyhow!(
            "nothing older to summarize (single indivisible message group, ~{pre_tokens} tokens)"
        ));
    }

    // Keep the newest groups that fit the keep budget; never split a group and
    // always keep at least the newest group.
    let mut kept_start = groups.len();
    let mut kept_tokens = 0usize;
    for gi in (0..groups.len()).rev() {
        let gt = group_tokens(req.messages, &groups[gi]);
        if kept_start == groups.len() {
            // Always keep the newest group.
            kept_start = gi;
            kept_tokens = gt;
            continue;
        }
        if kept_tokens + gt > keep_budget {
            break;
        }
        kept_start = gi;
        kept_tokens += gt;
    }
    if kept_start == 0 {
        return Err(anyhow!(
            "nothing older to summarize after keeping recent messages"
        ));
    }

    let older_groups = &groups[..kept_start];
    let kept_groups = &groups[kept_start..];
    let mut older_transcripts = Vec::new();
    for group in older_groups {
        let mut t = String::new();
        for idx in group {
            let msg = &req.messages[*idx];
            t.push_str(&render_message_for_summary(msg));
            t.push_str("\n\n");
        }
        older_transcripts.push(t);
    }
    // Group transcripts into chunks that fit the summarizer input budget.
    let chunk_budget = plan
        .window
        .saturating_sub(plan.reserve)
        .min(plan.threshold)
        .saturating_sub(512)
        .max(256);
    let mut chunks: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_tokens = 0usize;
    for t in older_transcripts {
        let t_tokens = estimate_text_tokens(&t) + 8;
        if t_tokens > chunk_budget {
            if !cur.is_empty() {
                chunks.push(std::mem::take(&mut cur));
                cur_tokens = 0;
            }
            chunks.extend(split_text_by_tokens(&t, chunk_budget));
            continue;
        }
        if !cur.is_empty() && cur_tokens + t_tokens > chunk_budget {
            chunks.push(std::mem::take(&mut cur));
            cur_tokens = 0;
        }
        cur.push_str(&t);
        cur_tokens += t_tokens;
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }

    let goal_header = req.goal_context.unwrap_or("");
    let header = format!(
        "Workspace root: {}\nActive goal / context: {}\n",
        req.workspace_root.display(),
        if goal_header.is_empty() {
            "(none)"
        } else {
            goal_header
        }
    );

    let mut summary_calls = 0usize;
    let mut partials = Vec::new();
    for (idx, chunk) in chunks.iter().enumerate() {
        let prompt = format!(
            "{header}\nSummarize this earlier conversation segment ({}/{}) into a compact factual handoff.\n\n{chunk}",
            idx + 1,
            chunks.len()
        );
        let summary = summarize_once(req.client, &prompt).await?;
        summary_calls += 1;
        partials.push(summary);
    }
    let summary = merge_summaries(
        req.client,
        &header,
        partials,
        chunk_budget,
        &mut summary_calls,
    )
    .await?;

    let kept_from_seq = kept_groups
        .first()
        .and_then(|g| g.first())
        .map(|idx| req.message_seqs[*idx])
        .unwrap_or_else(|| req.log.next_seq());
    let compaction_seq = req.log.next_seq();
    let kept_indices: Vec<usize> = kept_groups.iter().flatten().copied().collect();
    let mut new_messages = Vec::with_capacity(1 + kept_indices.len());
    let mut new_seqs = Vec::with_capacity(1 + kept_indices.len());
    let summary_message = ChatMessage::user(format!("[Compacted conversation summary]\n{summary}"));
    new_messages.push(summary_message);
    new_seqs.push(compaction_seq);
    for idx in kept_indices {
        new_messages.push(req.messages[idx].clone());
        new_seqs.push(req.message_seqs[idx]);
    }
    let post_tokens = estimate_conversation_tokens(&new_messages);
    req.log.append(
        "compaction",
        json!({
            "strategy": "summary",
            "summary": summary,
            "kept_from_seq": kept_from_seq,
            "trigger": req.trigger,
            "pre_tokens": pre_tokens,
            "post_tokens": post_tokens,
            "summarized_groups": older_groups.len(),
            "kept_groups": kept_groups.len(),
            "summary_calls": summary_calls,
            "context_limit": req.context_limit,
        }),
    )?;
    Ok(CompactionOutcome {
        messages: new_messages,
        message_seqs: new_seqs,
        summary,
        kept_from_seq,
        pre_tokens,
        post_tokens,
        summarized_groups: older_groups.len(),
        kept_groups: kept_groups.len(),
        summary_calls,
    })
}

fn render_message_for_summary(m: &ChatMessage) -> String {
    match m.role.as_str() {
        "user" => format!("USER:\n{}", m.content.clone().unwrap_or_default()),
        "assistant" => {
            let mut s = String::new();
            if let Some(r) = &m.reasoning_content {
                if !r.is_empty() {
                    s.push_str(&format!("ASSISTANT_REASONING:\n{r}\n"));
                }
            }
            let content = m.content.clone().unwrap_or_default();
            if !content.is_empty() {
                s.push_str(&format!("ASSISTANT:\n{content}\n"));
            }
            if let Some(tcs) = &m.tool_calls {
                for tc in tcs {
                    s.push_str(&format!(
                        "TOOL_CALL id={} name={} arguments={}\n",
                        tc.id, tc.function.name, tc.function.arguments
                    ));
                }
            }
            s
        }
        "tool" => format!(
            "TOOL_RESULT id={}:\n{}",
            m.tool_call_id.clone().unwrap_or_default(),
            m.content.clone().unwrap_or_default()
        ),
        other => format!("{other}:\n{}", m.content.clone().unwrap_or_default()),
    }
}

fn split_text_by_tokens(text: &str, budget_tokens: usize) -> Vec<String> {
    // Approximate byte budget for ASCII-heavy text; CJK chars ~1 token each.
    let budget_tokens = budget_tokens.max(64);
    let mut chunks = Vec::new();
    let mut cur = String::new();
    for line in text.split_inclusive('\n') {
        // Very long single lines are split further by characters.
        let mut remaining = line;
        while !remaining.is_empty() {
            let cur_tokens = estimate_text_tokens(&cur);
            if cur_tokens >= budget_tokens {
                chunks.push(std::mem::take(&mut cur));
            }
            let room = budget_tokens
                .saturating_sub(estimate_text_tokens(&cur))
                .max(16);
            if estimate_text_tokens(remaining) <= room {
                cur.push_str(remaining);
                break;
            }
            // Take a prefix that fits the room.
            let mut taken = String::new();
            let mut taken_tokens = 0usize;
            for ch in remaining.chars() {
                let cost = if ch.is_ascii() { 0.25f64 } else { 1.0 };
                if taken_tokens as f64 + cost > room as f64 && !taken.is_empty() {
                    break;
                }
                taken.push(ch);
                taken_tokens = (taken_tokens as f64 + cost).ceil() as usize;
            }
            if taken.is_empty() {
                break;
            }
            cur.push_str(&taken);
            chunks.push(std::mem::take(&mut cur));
            remaining = &remaining[taken.len()..];
        }
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

async fn summarize_once(client: &ProviderClient, prompt: &str) -> Result<String> {
    let resp = client
        .chat_with(
            COMPACT_SYSTEM_PROMPT,
            &[ChatMessage::user(prompt)],
            Vec::new(),
        )
        .await
        .map_err(|e| anyhow!("compaction summary call failed: {e}"))?;
    let text = resp.message.content.unwrap_or_default();
    if text.trim().is_empty() {
        return Err(anyhow!("compaction summary call returned empty content"));
    }
    Ok(text.trim().to_string())
}

async fn merge_summaries(
    client: &ProviderClient,
    header: &str,
    partials: Vec<String>,
    chunk_budget: usize,
    summary_calls: &mut usize,
) -> Result<String> {
    if partials.is_empty() {
        return Err(anyhow!("no partial summaries produced"));
    }
    if partials.len() == 1 {
        let only = partials.into_iter().next().unwrap();
        if estimate_text_tokens(&only) <= chunk_budget {
            return Ok(only);
        }
        let prompt = format!(
            "{header}\nMerge and condense the following summary into one compact handoff summary.\n\n{only}"
        );
        *summary_calls += 1;
        return summarize_once(client, &prompt).await;
    }
    let combined = partials.join("\n\n---\n\n");
    if estimate_text_tokens(&combined) <= chunk_budget {
        let prompt = format!(
            "{header}\nMerge these partial summaries into one compact factual handoff summary. Preserve goals, instructions, changes, unresolved items, failures, verification evidence, and artifact paths.\n\n{combined}"
        );
        *summary_calls += 1;
        return summarize_once(client, &prompt).await;
    }
    // Split combined partials and summarize recursively.
    let pieces = split_text_by_tokens(&combined, chunk_budget);
    let mut next = Vec::new();
    for piece in pieces {
        let prompt = format!(
            "{header}\nMerge and condense these partial summaries into one compact summary.\n\n{piece}"
        );
        *summary_calls += 1;
        next.push(summarize_once(client, &prompt).await?);
    }
    Box::pin(merge_summaries(
        client,
        header,
        next,
        chunk_budget,
        summary_calls,
    ))
    .await
}

/// Summarize an older span directly (used by forced retry after context-length errors).
pub async fn summarize_for_retry(
    client: &ProviderClient,
    header: &str,
    text: &str,
    window: usize,
    reserve: usize,
) -> Result<String> {
    let budget = window.saturating_sub(reserve).saturating_sub(512).max(256);
    let chunks = split_text_by_tokens(text, budget);
    let mut calls = 0usize;
    let mut partials = Vec::new();
    for chunk in chunks {
        let prompt = format!("{header}\nSummarize this conversation segment.\n\n{chunk}");
        partials.push(summarize_once(client, &prompt).await?);
        calls += 1;
    }
    merge_summaries(client, header, partials, budget, &mut calls).await
}

/// Helper used by tests to check that tool call/result pairs never split.
pub fn validate_no_split_tool_pairs(messages: &[ChatMessage]) -> bool {
    let groups = group_messages(messages);
    let mut count = 0usize;
    for g in &groups {
        count += g.len();
    }
    if count != messages.len() {
        return false;
    }
    // Every assistant tool_calls message must be followed by tool results for
    // all of its IDs within the same group.
    for g in groups {
        let first = &messages[g[0]];
        if first.role == "assistant" {
            if let Some(tcs) = &first.tool_calls {
                if !tcs.is_empty() {
                    let mut ids: Vec<String> = tcs.iter().map(|t| t.id.clone()).collect();
                    for idx in g.iter().skip(1) {
                        if let Some(id) = &messages[*idx].tool_call_id {
                            ids.retain(|x| x != id);
                        }
                    }
                    if !ids.is_empty() {
                        return false;
                    }
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_window_limits_reserve_and_keep() {
        let cfg = CompactConfig::default();
        let plan = plan_for(16_000, &cfg);
        assert!(plan.small_window);
        assert_eq!(plan.reserve, 4_000);
        assert!(plan.keep_recent <= (16_000 - 4_000) / 2);
        assert_eq!(plan.threshold, 12_000);
    }

    #[test]
    fn large_window_uses_defaults() {
        let cfg = CompactConfig::default();
        let plan = plan_for(1_000_000, &cfg);
        assert!(!plan.small_window);
        assert_eq!(plan.reserve, 16_384);
        assert_eq!(plan.keep_recent, 32_768);
        let expected = ((1_000_000f64) * 0.85) as usize;
        assert_eq!(plan.threshold, expected.min(1_000_000 - 16_384));
    }

    #[test]
    fn groups_keep_tool_pairs() {
        let msgs = vec![
            ChatMessage::user("hi"),
            ChatMessage::assistant(
                None,
                None,
                Some(vec![crate::provider::ToolCall {
                    id: "a".into(),
                    kind: "function".into(),
                    function: crate::provider::FunctionCall {
                        name: "bash".into(),
                        arguments: "{}".into(),
                    },
                }]),
            ),
            ChatMessage::tool("a", "out"),
            ChatMessage::user("next"),
        ];
        let groups = group_messages(&msgs);
        assert_eq!(groups, vec![vec![0], vec![1, 2], vec![3]]);
        assert!(validate_no_split_tool_pairs(&msgs));
    }
}
