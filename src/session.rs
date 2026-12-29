use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::paths::XdgPaths;
use crate::provider::{ChatMessage, ToolCall, Usage};
use crate::util::{
    canonical_or_normalized, now_utc_rfc3339, random_hex, sha256_hex, workspace_hash,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogEvent {
    pub seq: u64,
    pub session_id: String,
    pub ts: String,
    pub kind: String,
    #[serde(flatten)]
    pub data: Value,
}

impl LogEvent {
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.data.get(key).and_then(|v| v.as_str())
    }
    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.data.get(key).and_then(|v| v.as_u64())
    }
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.data.get(key).and_then(|v| v.as_bool())
    }
}

#[derive(Debug, Clone)]
pub struct RecoveryInfo {
    pub truncated_tail_bytes: usize,
    pub recovered_events: usize,
    pub dropped_bytes: usize,
}

pub struct SessionLog {
    pub session_id: String,
    pub workspace_root: PathBuf,
    pub path: Option<PathBuf>,
    pub events: Vec<LogEvent>,
    seq: u64,
    file: Option<File>,
}

impl SessionLog {
    pub fn new_id() -> String {
        let secs = crate::util::now_unix_secs() as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe {
            libc::gmtime_r(&secs, &mut tm);
        }
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}-{}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
            random_hex(4)
        )
    }

    /// Create a new session log file (or an ephemeral in-memory log when
    /// `ephemeral` is true or `paths` is None).
    pub fn create(
        paths: Option<&XdgPaths>,
        workspace_root: &Path,
        session_id: Option<String>,
        ephemeral: bool,
    ) -> Result<Self> {
        let workspace_root = canonical_or_normalized(workspace_root);
        let session_id = session_id.unwrap_or_else(Self::new_id);
        let mut log = Self {
            session_id,
            workspace_root,
            path: None,
            events: Vec::new(),
            seq: 0,
            file: None,
        };
        if !ephemeral {
            if let Some(paths) = paths {
                let path = paths.session_file(&log.workspace_root, &log.session_id);
                if let Some(parent) = path.parent() {
                    crate::util::ensure_dir_mode(parent, 0o700)?;
                }
                let file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(&path)
                    .with_context(|| format!("opening session log {}", path.display()))?;
                log.path = Some(path);
                log.file = Some(file);
            }
        }
        Ok(log)
    }

    /// Open an existing session log, detecting a truncated trailing record.
    pub fn open(_paths: &XdgPaths, path: &Path) -> Result<(Self, RecoveryInfo)> {
        let mut bytes = Vec::new();
        File::open(path)
            .with_context(|| format!("opening session log {}", path.display()))?
            .read_to_end(&mut bytes)?;
        let mut valid_events = Vec::new();
        let mut session_id: Option<String> = None;
        let mut workspace_root: Option<PathBuf> = None;
        let mut seq_expected: u64 = 0;
        let mut last_good_end = 0usize;
        let mut dropped_bytes = 0usize;
        let mut truncated_tail_bytes = 0usize;

        let mut start = 0usize;
        let mut line_no = 0usize;
        while start < bytes.len() {
            let (line_end, next_start) = match bytes[start..].iter().position(|b| *b == b'\n') {
                Some(pos) => (start + pos, start + pos + 1),
                None => (bytes.len(), bytes.len()),
            };
            let line_bytes = &bytes[start..line_end];
            let is_last_no_newline = next_start == bytes.len() && line_end == bytes.len();
            line_no += 1;
            if line_bytes.is_empty() {
                start = next_start;
                last_good_end = next_start;
                continue;
            }
            match serde_json::from_slice::<LogEvent>(line_bytes) {
                Ok(ev) => {
                    // Validate monotonic seq and consistent session id.
                    if ev.seq != seq_expected + 1 {
                        // Allow gap? Plan requires monotonic increasing; reject
                        // duplicate/decreasing seq as corruption.
                        if ev.seq <= seq_expected {
                            return Err(anyhow!(
                                "corrupt session log {}: non-monotonic seq {} after {} at line {}",
                                path.display(),
                                ev.seq,
                                seq_expected,
                                line_no
                            ));
                        }
                    }
                    if let Some(sid) = &session_id {
                        if sid != &ev.session_id {
                            return Err(anyhow!(
                                "corrupt session log {}: session_id changed at line {}",
                                path.display(),
                                line_no
                            ));
                        }
                    } else {
                        session_id = Some(ev.session_id.clone());
                    }
                    if ev.kind == "session" {
                        if let Some(root) = ev.get_str("workspace_root") {
                            workspace_root = Some(PathBuf::from(root));
                        }
                    }
                    seq_expected = ev.seq;
                    valid_events.push(ev);
                    start = next_start;
                    last_good_end = next_start;
                }
                Err(e) => {
                    let at_tail = is_last_no_newline
                        || bytes[next_start..].iter().all(|b| b.is_ascii_whitespace());
                    if at_tail {
                        truncated_tail_bytes = bytes.len() - start;
                        dropped_bytes = truncated_tail_bytes;
                        break;
                    }
                    return Err(anyhow!(
                        "corrupt session log {} at line {}: {e}",
                        path.display(),
                        line_no
                    ));
                }
            }
        }

        // Repair a partially written trailing record so new appends stay valid.
        if truncated_tail_bytes > 0 {
            let f = OpenOptions::new().write(true).open(path)?;
            f.set_len(last_good_end as u64)?;
            f.sync_all().ok();
        }

        let session_id = session_id
            .ok_or_else(|| anyhow!("session log {} has no valid events", path.display()))?;
        let workspace_root = workspace_root.unwrap_or_else(|| PathBuf::from("/"));
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(path)?;
        let recovered_events = valid_events.len();
        let log = Self {
            session_id,
            workspace_root,
            path: Some(path.to_path_buf()),
            events: valid_events,
            seq: seq_expected,
            file: Some(file),
        };
        Ok((
            log,
            RecoveryInfo {
                truncated_tail_bytes,
                recovered_events,
                dropped_bytes,
            },
        ))
    }

    pub fn append(&mut self, kind: &str, data: Value) -> Result<&LogEvent> {
        self.seq += 1;
        let ts = now_utc_rfc3339();
        let mut full = serde_json::Map::new();
        full.insert("seq".into(), Value::from(self.seq));
        full.insert("session_id".into(), Value::String(self.session_id.clone()));
        full.insert("ts".into(), Value::String(ts.clone()));
        full.insert("kind".into(), Value::String(kind.to_string()));
        let mut data_only = serde_json::Map::new();
        if let Value::Object(map) = data {
            for (k, v) in map {
                if k == "seq" || k == "session_id" || k == "ts" || k == "kind" {
                    continue;
                }
                data_only.insert(k.clone(), v.clone());
                full.insert(k, v);
            }
        }
        let value = Value::Object(full);
        let line = serde_json::to_string(&value)?;
        if let Some(file) = self.file.as_mut() {
            file.write_all(line.as_bytes())?;
            file.write_all(b"\n")?;
            file.flush()?;
        }
        let event = LogEvent {
            seq: self.seq,
            session_id: self.session_id.clone(),
            ts,
            kind: kind.to_string(),
            data: Value::Object(data_only),
        };
        self.events.push(event);
        Ok(self.events.last().unwrap())
    }

    pub fn next_seq(&self) -> u64 {
        self.seq + 1
    }

    pub fn workspace_hash(&self) -> String {
        workspace_hash(&self.workspace_root)
    }
}

#[derive(Clone, Debug)]
pub struct SessionSummary {
    pub session_id: String,
    pub path: PathBuf,
    pub workspace_root: PathBuf,
    pub model: Option<String>,
    pub started_ts: Option<String>,
    pub modified: Option<std::time::SystemTime>,
    pub first_user_preview: Option<String>,
    pub event_count: usize,
    pub goal_hash: Option<String>,
}

pub fn list_sessions(
    paths: &XdgPaths,
    workspace_root: Option<&Path>,
    all: bool,
) -> Result<Vec<SessionSummary>> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if all {
        let root = paths.sessions_root();
        if root.is_dir() {
            for entry in fs::read_dir(&root)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    dirs.push(entry.path());
                }
            }
        }
    } else if let Some(root) = workspace_root {
        let dir = paths.session_dir_for_workspace(&canonical_or_normalized(root));
        if dir.is_dir() {
            dirs.push(dir);
        }
    }
    let mut out = Vec::new();
    for dir in dirs {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            if let Some(summary) = summarize_session_file(&path) {
                out.push(summary);
            }
        }
    }
    out.sort_by(|a, b| {
        b.started_ts
            .cmp(&a.started_ts)
            .then_with(|| b.session_id.cmp(&a.session_id))
    });
    Ok(out)
}

fn summarize_session_file(path: &Path) -> Option<SessionSummary> {
    let text = fs::read_to_string(path).ok()?;
    let mut session_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let mut workspace_root: Option<PathBuf> = None;
    let mut model = None;
    let mut started_ts = None;
    let mut first_user_preview = None;
    let mut event_count = 0usize;
    let mut goal_hash = None;
    for line in text.lines() {
        let Ok(ev) = serde_json::from_str::<LogEvent>(line) else {
            continue;
        };
        event_count += 1;
        session_id = ev.session_id.clone();
        if ev.kind == "session" {
            workspace_root = ev.get_str("workspace_root").map(PathBuf::from);
            model = ev.get_str("model").map(|s| s.to_string());
            started_ts = Some(ev.ts.clone());
        }
        if ev.kind == "user" && first_user_preview.is_none() {
            if let Some(c) = ev.get_str("content") {
                let one_line: String = c
                    .chars()
                    .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
                    .take(120)
                    .collect();
                first_user_preview = Some(one_line);
            }
        }
        if ev.kind == "goal" {
            goal_hash = ev.get_str("content_hash").map(|s| s.to_string());
        }
    }
    if event_count == 0 {
        return None;
    }
    let modified = fs::metadata(path).and_then(|m| m.modified()).ok();
    Some(SessionSummary {
        session_id,
        path: path.to_path_buf(),
        workspace_root: workspace_root.unwrap_or_else(|| PathBuf::from("/")),
        model,
        started_ts,
        modified,
        first_user_preview,
        event_count,
        goal_hash,
    })
}

pub fn find_session_for_workspace(
    paths: &XdgPaths,
    workspace_root: &Path,
) -> Result<Option<PathBuf>> {
    let dir = paths.session_dir_for_workspace(&canonical_or_normalized(workspace_root));
    if dir.is_dir() {
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                return Ok(Some(path));
            }
        }
    }
    Ok(None)
}

pub fn resolve_session_path(
    paths: &XdgPaths,
    workspace_root: Option<&Path>,
    selector: &str,
    all: bool,
) -> Result<PathBuf> {
    let sessions = list_sessions(paths, workspace_root, all)?;
    // Exact id or unique prefix match.
    let exact: Vec<_> = sessions
        .iter()
        .filter(|s| s.session_id == selector)
        .collect();
    if let Some(s) = exact.first() {
        return Ok(s.path.clone());
    }
    let prefix: Vec<_> = sessions
        .iter()
        .filter(|s| s.session_id.starts_with(selector))
        .collect();
    if prefix.len() == 1 {
        return Ok(prefix[0].path.clone());
    }
    // Allow a direct path (tests/diagnostics).
    let p = PathBuf::from(selector);
    if p.is_file() {
        return Ok(p);
    }
    if prefix.is_empty() {
        Err(anyhow!(
            "session '{}' not found{}",
            selector,
            if all {
                ""
            } else {
                " in this workspace (try --all)"
            }
        ))
    } else {
        Err(anyhow!(
            "session prefix '{}' is ambiguous ({} matches)",
            selector,
            prefix.len()
        ))
    }
}

/// Reconstruct the provider conversation from log events, honoring the latest
/// compaction boundary (summary + kept recent events).
pub fn reconstruct_messages(events: &[LogEvent]) -> Vec<ChatMessage> {
    reconstruct_messages_with_seqs(events).0
}

/// Reconstruct the provider conversation together with the originating event
/// sequence for each message (used to maintain compaction boundaries).
pub fn reconstruct_messages_with_seqs(events: &[LogEvent]) -> (Vec<ChatMessage>, Vec<u64>) {
    let last_compaction = events.iter().rposition(|e| e.kind == "compaction");
    let mut out = Vec::new();
    let mut seqs = Vec::new();
    let mut min_seq: u64 = 0;
    if let Some(idx) = last_compaction {
        let comp = &events[idx];
        let comp_seq = comp.seq;
        min_seq = comp.get_u64("kept_from_seq").unwrap_or(comp_seq);
        if let Some(summary) = comp.get_str("summary") {
            out.push(ChatMessage::user(format!(
                "[Compacted conversation summary]\n{summary}"
            )));
            seqs.push(comp_seq);
        } else if let Some(items) = comp.data.get("native_items").and_then(|v| v.as_array()) {
            // Native compacted items are stored verbatim and replayed.
            for item in items {
                if let Ok(m) = serde_json::from_value::<ChatMessage>(item.clone()) {
                    out.push(m);
                    seqs.push(comp_seq);
                }
            }
        }
    }
    for ev in events {
        if let Some(idx) = last_compaction {
            let comp_seq = events[idx].seq;
            if ev.seq == comp_seq {
                continue;
            }
            if ev.seq < comp_seq && ev.seq < min_seq {
                continue;
            }
        }
        match ev.kind.as_str() {
            "user" => {
                let replay = ev.get_bool("replay").unwrap_or(true);
                if replay {
                    if let Some(c) = ev.get_str("content") {
                        out.push(ChatMessage::user(c));
                        seqs.push(ev.seq);
                    }
                }
            }
            "assistant" => {
                let content = ev.get_str("content").map(|s| s.to_string());
                let reasoning = ev.get_str("reasoning_content").map(|s| s.to_string());
                let tool_calls: Option<Vec<ToolCall>> = ev
                    .data
                    .get("tool_calls")
                    .filter(|v| !v.is_null())
                    .and_then(|v| serde_json::from_value(v.clone()).ok());
                out.push(ChatMessage::assistant(content, reasoning, tool_calls));
                seqs.push(ev.seq);
            }
            "tool_result" => {
                if let (Some(id), Some(content)) =
                    (ev.get_str("tool_call_id"), ev.get_str("content"))
                {
                    out.push(ChatMessage::tool(id, content));
                    seqs.push(ev.seq);
                }
            }
            _ => {}
        }
    }
    (out, seqs)
}

pub fn event_usage(ev: &LogEvent) -> Option<Usage> {
    if ev.kind != "assistant" {
        return None;
    }
    ev.data
        .get("usage")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value::<Usage>(v.clone()).ok())
}

pub fn event_tool_result_parts(ev: &LogEvent) -> Option<(String, String)> {
    if ev.kind != "tool_result" {
        return None;
    }
    Some((
        ev.get_str("tool_call_id")?.to_string(),
        ev.get_str("content")?.to_string(),
    ))
}

pub fn sha256_json(v: &Value) -> String {
    sha256_hex(v.to_string().as_bytes())
}

/// Append a compact human-readable transcript line for debugging/history.
pub fn write_history(paths: &XdgPaths, session_id: &str, workspace_root: &Path, text: &str) {
    let line = json!({
        "ts": now_utc_rfc3339(),
        "session_id": session_id,
        "workspace_root": workspace_root,
        "text": text,
    });
    let _ = crate::util::append_line_mode(&paths.history_file(), &line.to_string(), 0o600);
}
