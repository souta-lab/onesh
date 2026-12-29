//! Thin provider adapter over OpenAI-compatible Chat Completions streaming
//! (DeepSeek native API is OpenAI-compatible and adds reasoning/cache fields).
//!
//! Compatibility is tracked per endpoint/mode/model combination; this module
//! only claims verified behavior for what tests exercise against mock servers.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::catalog::load_catalog;
use crate::config::{
    default_api_key_env, default_base_url, parse_model_ref, Config, ModelInfo, ProviderConfig,
    ResolvedModel,
};
use crate::paths::XdgPaths;
use crate::prompt::{bash_tool_definition, system_message};
use crate::util::floor_char_boundary;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Usage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_hit_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_miss_tokens: Option<u64>,
}

impl Usage {
    pub fn merge_missing(&mut self, other: &Usage) {
        if self.input_tokens.is_none() {
            self.input_tokens = other.input_tokens;
        }
        if self.output_tokens.is_none() {
            self.output_tokens = other.output_tokens;
        }
        if self.total_tokens.is_none() {
            self.total_tokens = other.total_tokens;
        }
        if self.cache_hit_tokens.is_none() {
            self.cache_hit_tokens = other.cache_hit_tokens;
        }
        if self.cache_miss_tokens.is_none() {
            self.cache_miss_tokens = other.cache_miss_tokens;
        }
    }

    pub fn accumulate(&mut self, other: &Usage) {
        fn add(a: &mut Option<u64>, b: Option<u64>) {
            if let Some(v) = b {
                *a = Some(a.unwrap_or(0) + v);
            }
        }
        add(&mut self.input_tokens, other.input_tokens);
        add(&mut self.output_tokens, other.output_tokens);
        add(&mut self.total_tokens, other.total_tokens);
        add(&mut self.cache_hit_tokens, other.cache_hit_tokens);
        add(&mut self.cache_miss_tokens, other.cache_miss_tokens);
    }

    pub fn cache_hit_rate(&self) -> Option<f64> {
        match (self.cache_hit_tokens, self.cache_miss_tokens) {
            (Some(hit), Some(miss)) if hit + miss > 0 => Some(hit as f64 / (hit + miss) as f64),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type", default = "default_tool_type")]
    pub kind: String,
    pub function: FunctionCall,
}

fn default_tool_type() -> String {
    "function".to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: Some(content.into()),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
            name: None,
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: Some(content.into()),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
            name: None,
        }
    }
    pub fn assistant(
        content: Option<String>,
        reasoning_content: Option<String>,
        tool_calls: Option<Vec<ToolCall>>,
    ) -> Self {
        Self {
            role: "assistant".into(),
            content,
            reasoning_content,
            tool_calls,
            tool_call_id: None,
            name: None,
        }
    }
    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: Some(content.into()),
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
            name: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChatResponse {
    pub message: ChatMessage,
    pub finish_reason: Option<String>,
    pub usage: Option<Usage>,
    pub model: Option<String>,
    pub streamed_chunks: usize,
}

/// Live stream notifications for the main conversation UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    /// A new request attempt is starting; discard any buffered partial text.
    Reset,
    /// Newly streamed assistant `content` text.
    Delta(String),
}

#[derive(Debug, Clone)]
pub enum ProviderError {
    Api {
        status: u16,
        message: String,
        retryable: bool,
        context_length: bool,
    },
    Transport(String),
    Protocol(String),
    Auth(String),
    Config(String),
}

impl ProviderError {
    pub fn retryable(&self) -> bool {
        match self {
            ProviderError::Api { retryable, .. } => *retryable,
            ProviderError::Transport(_) => true,
            _ => false,
        }
    }
    pub fn is_context_length(&self) -> bool {
        matches!(
            self,
            ProviderError::Api {
                context_length: true,
                ..
            }
        )
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderError::Api {
                status,
                message,
                context_length,
                ..
            } => {
                write!(f, "provider HTTP {status}: {message}")?;
                if *context_length {
                    write!(f, " (context length exceeded)")?;
                }
                Ok(())
            }
            ProviderError::Transport(m) => write!(f, "provider transport error: {m}"),
            ProviderError::Protocol(m) => write!(f, "provider protocol error: {m}"),
            ProviderError::Auth(m) => write!(f, "provider auth error: {m}"),
            ProviderError::Config(m) => write!(f, "provider config error: {m}"),
        }
    }
}

impl std::error::Error for ProviderError {}

pub type PResult<T> = Result<T, ProviderError>;

pub struct ProviderClient {
    pub model: ResolvedModel,
    http: reqwest::Client,
    auth: Option<String>,
    max_retries: u32,
    api_key_env: Option<String>,
}

struct PreparedRequest {
    url: String,
    body: Value,
}

impl ProviderClient {
    pub async fn new(
        model: ResolvedModel,
        max_retries: u32,
        api_key_env: Option<String>,
    ) -> PResult<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| ProviderError::Transport(e.to_string()))?;
        let auth = resolve_auth(&model).await?;
        Ok(Self {
            model,
            http,
            auth,
            max_retries,
            api_key_env,
        })
    }

    pub fn auth_env_name(&self) -> Option<&str> {
        self.api_key_env.as_deref()
    }

    fn prepare(&self, body: Value) -> PreparedRequest {
        let base = self.model.base_url.trim_end_matches('/');
        let url = format!("{}/chat/completions", base);
        PreparedRequest { url, body }
    }

    /// Chat with the fixed OneSH system prompt and bash tool.
    pub async fn chat(&self, messages: &[ChatMessage]) -> PResult<ChatResponse> {
        let tools = vec![bash_tool_definition()];
        self.chat_with("", messages, tools).await
    }

    /// Chat with an explicit system prompt and tool list (judge/compaction).
    /// `system` is prepended as the first message; pass "" if messages already
    /// contain the system message.
    pub async fn chat_with(
        &self,
        system: &str,
        messages: &[ChatMessage],
        tools: Vec<Value>,
    ) -> PResult<ChatResponse> {
        if self.model.api != "openai"
            && self.model.api != "openai-compatible"
            && self.model.api != "deepseek"
        {
            return Err(ProviderError::Config(format!(
                "API mode '{}' for provider '{}' is not supported by the v0.1 adapter",
                self.model.api, self.model.provider
            )));
        }
        let mut all_messages = Vec::with_capacity(messages.len() + 1);
        if system.is_empty() {
            if messages
                .first()
                .map(|m| m.role == "system")
                .unwrap_or(false)
            {
                all_messages.extend_from_slice(messages);
            } else {
                all_messages.push(ChatMessage::system(crate::prompt::SYSTEM_PROMPT));
                all_messages.extend_from_slice(messages);
            }
        } else {
            all_messages.push(ChatMessage::system(system));
            all_messages.extend_from_slice(messages);
        }
        let messages_json = self.messages_to_json(&all_messages);
        let mut body = json!({
            "model": self.model.model,
            "messages": messages_json,
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        let prep = self.prepare(body);
        self.send_with_retry(prep, None).await
    }

    /// Chat using the fixed system prompt; system_message() is not duplicated if
    /// the caller already placed it first.
    pub async fn chat_fixed(&self, messages: &[ChatMessage]) -> PResult<ChatResponse> {
        self.chat_fixed_inner(messages, None).await
    }

    /// Like [`chat_fixed`], but also reports assistant content deltas live.
    pub async fn chat_fixed_streaming(
        &self,
        messages: &[ChatMessage],
        on_event: &(dyn Fn(StreamEvent) + Send + Sync),
    ) -> PResult<ChatResponse> {
        self.chat_fixed_inner(messages, Some(on_event)).await
    }

    async fn chat_fixed_inner(
        &self,
        messages: &[ChatMessage],
        on_event: Option<&(dyn Fn(StreamEvent) + Send + Sync)>,
    ) -> PResult<ChatResponse> {
        // Normally main conversation messages exclude the system prompt.
        let mut body_messages = Vec::with_capacity(messages.len() + 1);
        if messages
            .first()
            .map(|m| m.role == "system")
            .unwrap_or(false)
        {
            body_messages.extend_from_slice(messages);
        } else {
            let sys: ChatMessage = serde_json::from_value(system_message()).unwrap();
            body_messages.push(sys);
            body_messages.extend_from_slice(messages);
        }
        let mut body = json!({
            "model": self.model.model,
            "messages": self.messages_to_json(&body_messages),
            "tools": [bash_tool_definition()],
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        if let Some(effort) = &self.model.reasoning_effort {
            body["reasoning_effort"] = json!(effort);
        }
        if let Some(thinking) = self.model.thinking {
            body["thinking"] = json!({"type": if thinking { "enabled" } else { "disabled" }});
        }
        if let Some(max_tokens) = self.model.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        let prep = self.prepare(body);
        self.send_with_retry(prep, on_event).await
    }

    fn messages_to_json(&self, messages: &[ChatMessage]) -> Vec<Value> {
        messages
            .iter()
            .map(|m| {
                let mut obj = serde_json::Map::new();
                obj.insert("role".into(), Value::String(m.role.clone()));
                if m.role == "assistant" {
                    // Preserve assistant content even when empty if tool calls
                    // are present? Most providers accept omitted content.
                    if let Some(c) = &m.content {
                        if !c.is_empty() || m.tool_calls.is_none() {
                            obj.insert("content".into(), Value::String(c.clone()));
                        }
                    }
                    if self.model.send_reasoning_content {
                        if let Some(r) = &m.reasoning_content {
                            obj.insert("reasoning_content".into(), Value::String(r.clone()));
                        }
                    }
                    if let Some(tcs) = &m.tool_calls {
                        let calls: Vec<Value> = tcs
                            .iter()
                            .map(|tc| {
                                json!({
                                    "id": tc.id,
                                    "type": if tc.kind.is_empty() { "function" } else { tc.kind.as_str() },
                                    "function": {
                                        "name": tc.function.name,
                                        "arguments": tc.function.arguments,
                                    }
                                })
                            })
                            .collect();
                        obj.insert("tool_calls".into(), Value::Array(calls));
                    }
                } else if m.role == "tool" {
                    obj.insert(
                        "content".into(),
                        Value::String(m.content.clone().unwrap_or_default()),
                    );
                    if let Some(id) = &m.tool_call_id {
                        obj.insert("tool_call_id".into(), Value::String(id.clone()));
                    }
                    if let Some(name) = &m.name {
                        obj.insert("name".into(), Value::String(name.clone()));
                    }
                } else {
                    if let Some(c) = &m.content {
                        obj.insert("content".into(), Value::String(c.clone()));
                    }
                }
                Value::Object(obj)
            })
            .collect()
    }

    fn headers(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let user_agent = self
            .model
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("onesh/0.1.0");
        let mut req = req
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream, application/json")
            .header("User-Agent", user_agent);
        if let Some(key) = &self.auth {
            req = req.bearer_auth(key);
        }
        for (k, v) in &self.model.headers {
            if k.eq_ignore_ascii_case("user-agent") {
                continue;
            }
            req = req.header(k, v);
        }
        req
    }

    async fn send_with_retry(
        &self,
        prep: PreparedRequest,
        on_event: Option<&(dyn Fn(StreamEvent) + Send + Sync)>,
    ) -> PResult<ChatResponse> {
        let attempts = self.max_retries + 1;
        let mut last_err: Option<ProviderError> = None;
        for attempt in 0..attempts {
            if let Some(cb) = on_event {
                cb(StreamEvent::Reset);
            }
            let req = self.headers(self.http.post(&prep.url).json(&prep.body));
            let result = match req.send().await {
                Ok(resp) => self.handle_response(resp, on_event).await,
                Err(e) => Err(ProviderError::Transport(redact_transport_error(&e))),
            };
            match result {
                Ok(r) => return Ok(r),
                Err(e) => {
                    let retry = e.retryable();
                    last_err = Some(e);
                    if !retry || attempt + 1 >= attempts {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200 * (attempt as u64 + 1))).await;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| ProviderError::Transport("request failed".into())))
    }

    async fn handle_response(
        &self,
        resp: reqwest::Response,
        on_event: Option<&(dyn Fn(StreamEvent) + Send + Sync)>,
    ) -> PResult<ChatResponse> {
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let excerpt = truncate_chars(&body, 2000);
            let lower = excerpt.to_ascii_lowercase();
            let context_length = (status.as_u16() == 400 || status.as_u16() == 413)
                && (lower.contains("context length")
                    || lower.contains("context_length")
                    || lower.contains("maximum context")
                    || lower.contains("too long")
                    || lower.contains("reduce the length")
                    || lower.contains("token limit")
                    || lower.contains("exceeds"));
            let retryable = matches!(status.as_u16(), 408 | 409 | 429 | 500 | 502 | 503 | 504);
            return Err(ProviderError::Api {
                status: status.as_u16(),
                message: excerpt,
                retryable,
                context_length,
            });
        }
        if !content_type.contains("text/event-stream") {
            let text = resp
                .text()
                .await
                .map_err(|e| ProviderError::Transport(redact_transport_error(&e)))?;
            return parse_non_stream_response(&text);
        }
        let mut stream = resp.bytes_stream();
        let mut pending = Vec::<u8>::new();
        let mut content = String::new();
        let mut reasoning = String::new();
        let mut tool_acc: BTreeMap<usize, AccToolCall> = BTreeMap::new();
        let mut finish_reason: Option<String> = None;
        let mut usage: Option<Usage> = None;
        let mut model: Option<String> = None;
        let mut saw_done = false;
        let mut chunks = 0usize;

        while let Some(item) = stream.next().await {
            let bytes = item.map_err(|e| ProviderError::Transport(redact_transport_error(&e)))?;
            pending.extend_from_slice(&bytes);
            while let Some(pos) = pending.iter().position(|b| *b == b'\n') {
                let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line_bytes);
                let line = line.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("data:") {
                    let data = rest.trim_start();
                    if data == "[DONE]" {
                        saw_done = true;
                        continue;
                    }
                    if data.is_empty() {
                        continue;
                    }
                    let v: Value = serde_json::from_str(data)
                        .map_err(|e| ProviderError::Protocol(format!("invalid SSE JSON: {e}")))?;
                    chunks += 1;
                    if let Some(err) = v.get("error") {
                        return Err(ProviderError::Protocol(format!(
                            "provider error event: {}",
                            truncate_chars(&err.to_string(), 500)
                        )));
                    }
                    if let Some(m) = v.get("model").and_then(|m| m.as_str()) {
                        model = Some(m.to_string());
                    }
                    if let Some(u) = v.get("usage").and_then(parse_usage) {
                        usage = Some(u);
                    }
                    if let Some(choices) = v.get("choices").and_then(|c| c.as_array()) {
                        if let Some(choice) = choices.first() {
                            if let Some(fr) = choice.get("finish_reason").and_then(|f| f.as_str()) {
                                finish_reason = Some(fr.to_string());
                            }
                            let delta = choice
                                .get("delta")
                                .or_else(|| choice.get("message"))
                                .cloned()
                                .unwrap_or(Value::Null);
                            let before = content.len();
                            apply_delta(&delta, &mut content, &mut reasoning, &mut tool_acc)?;
                            if let Some(cb) = on_event {
                                if content.len() > before {
                                    cb(StreamEvent::Delta(content[before..].to_string()));
                                }
                            }
                        }
                    }
                }
                // Ignore SSE comments and `event:` lines; error events show up
                // as data JSON with an "error" field.
            }
        }
        if !pending.is_empty() {
            let line = String::from_utf8_lossy(&pending);
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("data:") {
                let data = rest.trim_start();
                if data == "[DONE]" {
                    saw_done = true;
                } else if !data.is_empty() {
                    if let Ok(v) = serde_json::from_str::<Value>(data) {
                        if let Some(u) = v.get("usage").and_then(parse_usage) {
                            usage = Some(u);
                        }
                        if let Some(choices) = v.get("choices").and_then(|c| c.as_array()) {
                            if let Some(choice) = choices.first() {
                                if let Some(fr) =
                                    choice.get("finish_reason").and_then(|f| f.as_str())
                                {
                                    finish_reason = Some(fr.to_string());
                                }
                                let delta = choice
                                    .get("delta")
                                    .or_else(|| choice.get("message"))
                                    .cloned()
                                    .unwrap_or(Value::Null);
                                let before = content.len();
                                apply_delta(&delta, &mut content, &mut reasoning, &mut tool_acc)?;
                                if let Some(cb) = on_event {
                                    if content.len() > before {
                                        cb(StreamEvent::Delta(content[before..].to_string()));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if !saw_done {
            return Err(ProviderError::Protocol("stream ended before [DONE]".into()));
        }
        let tool_calls = finalize_tool_calls(tool_acc)?;
        if finish_reason.as_deref() == Some("tool_calls") && tool_calls.is_none() {
            return Err(ProviderError::Protocol(
                "finish_reason=tool_calls but no tool calls were streamed".into(),
            ));
        }
        let message = ChatMessage::assistant(
            if content.is_empty() && tool_calls.is_some() {
                None
            } else {
                Some(content)
            },
            if reasoning.is_empty() {
                None
            } else {
                Some(reasoning)
            },
            tool_calls,
        );
        Ok(ChatResponse {
            message,
            finish_reason,
            usage,
            model,
            streamed_chunks: chunks,
        })
    }
}

struct AccToolCall {
    id: Option<String>,
    kind: String,
    name: String,
    arguments: String,
}

fn apply_delta(
    delta: &Value,
    content: &mut String,
    reasoning: &mut String,
    tool_acc: &mut BTreeMap<usize, AccToolCall>,
) -> PResult<()> {
    if let Some(c) = delta.get("content").and_then(|v| v.as_str()) {
        content.push_str(c);
    }
    if let Some(r) = delta.get("reasoning_content").and_then(|v| v.as_str()) {
        reasoning.push_str(r);
    }
    if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
        for tc in tcs {
            let index =
                tc.get("index").and_then(|v| v.as_u64()).ok_or_else(|| {
                    ProviderError::Protocol("tool_call delta missing index".into())
                })? as usize;
            let entry = tool_acc.entry(index).or_insert_with(|| AccToolCall {
                id: None,
                kind: "function".into(),
                name: String::new(),
                arguments: String::new(),
            });
            if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                if !id.is_empty() {
                    match &entry.id {
                        Some(existing) if existing != id => {
                            return Err(ProviderError::Protocol(format!(
                                "tool_call id changed within stream at index {index}: {existing} -> {id}"
                            )));
                        }
                        None => entry.id = Some(id.to_string()),
                        _ => {}
                    }
                }
            }
            if let Some(kind) = tc.get("type").and_then(|v| v.as_str()) {
                if !kind.is_empty() {
                    if entry.kind == "function" {
                        entry.kind = kind.to_string();
                    } else if entry.kind != kind {
                        return Err(ProviderError::Protocol(format!(
                            "tool_call type changed within stream at index {index}"
                        )));
                    }
                }
            }
            if let Some(func) = tc.get("function") {
                if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                    if !name.is_empty() {
                        if entry.name.is_empty() {
                            entry.name = name.to_string();
                        } else if entry.name != name {
                            return Err(ProviderError::Protocol(format!(
                                "tool_call function name changed within stream at index {index}: {} -> {name}",
                                entry.name
                            )));
                        }
                    }
                }
                if let Some(args) = func.get("arguments") {
                    match args {
                        Value::String(s) => entry.arguments.push_str(s),
                        Value::Null => {}
                        other => {
                            // Some compatible endpoints send arguments as an object.
                            entry.arguments.push_str(&other.to_string());
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn finalize_tool_calls(tool_acc: BTreeMap<usize, AccToolCall>) -> PResult<Option<Vec<ToolCall>>> {
    if tool_acc.is_empty() {
        return Ok(None);
    }
    let mut seen_ids = HashSet::new();
    let mut out = Vec::with_capacity(tool_acc.len());
    for (index, acc) in tool_acc {
        let id = acc.id.filter(|id| !id.is_empty()).ok_or_else(|| {
            ProviderError::Protocol(format!("tool_call at index {index} is missing an id"))
        })?;
        if !seen_ids.insert(id.clone()) {
            return Err(ProviderError::Protocol(format!(
                "duplicate tool_call id in response: {id}"
            )));
        }
        if acc.name.is_empty() {
            return Err(ProviderError::Protocol(format!(
                "tool_call {id} is missing function name"
            )));
        }
        out.push(ToolCall {
            id,
            kind: if acc.kind.is_empty() {
                "function".into()
            } else {
                acc.kind
            },
            function: FunctionCall {
                name: acc.name,
                arguments: acc.arguments,
            },
        });
    }
    Ok(Some(out))
}

fn parse_usage(v: &Value) -> Option<Usage> {
    let obj = v.as_object()?;
    if obj.is_empty() {
        return None;
    }
    let input = v.get("prompt_tokens").and_then(|x| x.as_u64());
    let output = v.get("completion_tokens").and_then(|x| x.as_u64());
    let total = v.get("total_tokens").and_then(|x| x.as_u64());
    let mut hit = v
        .get("prompt_cache_hit_tokens")
        .and_then(|x| x.as_u64())
        .or_else(|| {
            v.get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(|x| x.as_u64())
        })
        .or_else(|| v.get("cache_read_input_tokens").and_then(|x| x.as_u64()));
    let mut miss = v.get("prompt_cache_miss_tokens").and_then(|x| x.as_u64());
    if miss.is_none() {
        if let (Some(h), Some(input)) = (hit, input) {
            miss = Some(input.saturating_sub(h));
        }
    }
    if hit.is_none() {
        if let (Some(m), Some(input)) = (miss, input) {
            hit = Some(input.saturating_sub(m));
        }
    }
    Some(Usage {
        input_tokens: input,
        output_tokens: output,
        total_tokens: total,
        cache_hit_tokens: hit,
        cache_miss_tokens: miss,
    })
}

fn parse_non_stream_response(text: &str) -> PResult<ChatResponse> {
    let v: Value = serde_json::from_str(text)
        .map_err(|e| ProviderError::Protocol(format!("invalid JSON response: {e}")))?;
    if let Some(err) = v.get("error") {
        return Err(ProviderError::Protocol(format!(
            "provider error: {}",
            truncate_chars(&err.to_string(), 500)
        )));
    }
    let message_val = v
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .ok_or_else(|| ProviderError::Protocol("response has no choices".into()))?;
    let finish_reason = message_val
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .map(|s| s.to_string());
    let msg = message_val
        .get("message")
        .ok_or_else(|| ProviderError::Protocol("response missing message".into()))?;
    let content = msg
        .get("content")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    let reasoning = msg
        .get("reasoning_content")
        .and_then(|c| c.as_str())
        .map(|s| s.to_string());
    let mut tool_acc = BTreeMap::new();
    if let Some(tcs) = msg.get("tool_calls").and_then(|t| t.as_array()) {
        for (i, tc) in tcs.iter().enumerate() {
            let id = tc
                .get("id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ProviderError::Protocol("tool_call missing id".into()))?
                .to_string();
            let kind = tc
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("function")
                .to_string();
            let func = tc
                .get("function")
                .ok_or_else(|| ProviderError::Protocol("tool_call missing function".into()))?;
            let name = func
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ProviderError::Protocol("tool_call missing function name".into()))?
                .to_string();
            let arguments = match func.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            };
            tool_acc.insert(
                i,
                AccToolCall {
                    id: Some(id),
                    kind,
                    name,
                    arguments,
                },
            );
        }
    }
    let tool_calls = finalize_tool_calls(tool_acc)?;
    let message = ChatMessage::assistant(
        if content.is_empty() && tool_calls.is_some() {
            None
        } else {
            Some(content)
        },
        reasoning.filter(|r| !r.is_empty()),
        tool_calls,
    );
    Ok(ChatResponse {
        message,
        finish_reason,
        usage: v.get("usage").and_then(parse_usage),
        model: v
            .get("model")
            .and_then(|m| m.as_str())
            .map(|s| s.to_string()),
        streamed_chunks: 0,
    })
}

fn truncate_chars(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let end = floor_char_boundary(s, max_bytes);
    format!("{}…", &s[..end])
}

/// Remove URL credentials/API keys if they ever appear in transport errors.
fn redact_transport_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return "request timed out".into();
    }
    if e.is_connect() {
        return "connection failed".into();
    }
    if e.is_body() {
        return "body error".into();
    }
    if e.is_decode() {
        return "decode error".into();
    }
    if e.is_request() {
        return "request construction error".into();
    }
    "transport error".into()
}

async fn resolve_auth(model: &ResolvedModel) -> PResult<Option<String>> {
    if model.auth == "none" {
        return Ok(None);
    }
    if model.auth != "api_key" {
        return Err(ProviderError::Config(format!(
            "unsupported auth mode '{}' for provider '{}'",
            model.auth, model.provider
        )));
    }
    let env_name = model
        .api_key_env
        .clone()
        .unwrap_or_else(|| default_api_key_env(&model.provider));
    if let Ok(v) = std::env::var(&env_name) {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_string()));
        }
    }
    if let Some(cmd) = &model.auth_command {
        if cmd.is_empty() {
            return Err(ProviderError::Auth(format!(
                "empty auth_command for provider '{}'",
                model.provider
            )));
        }
        let mut command = tokio::process::Command::new(&cmd[0]);
        command.args(&cmd[1..]);
        command.stdin(std::process::Stdio::null());
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());
        let fut = command.output();
        let output = tokio::time::timeout(Duration::from_secs(15), fut)
            .await
            .map_err(|_| {
                ProviderError::Auth(format!(
                    "auth_command timed out for provider '{}'",
                    model.provider
                ))
            })?
            .map_err(|e| {
                // Never include captured output here; only the executable name.
                ProviderError::Auth(format!(
                    "failed to run auth_command '{}' for provider '{}': {}",
                    cmd[0],
                    model.provider,
                    if e.kind() == std::io::ErrorKind::NotFound {
                        "not found"
                    } else {
                        "execution failed"
                    }
                ))
            })?;
        if !output.status.success() {
            return Err(ProviderError::Auth(format!(
                "auth_command for provider '{}' exited with status {}",
                model.provider,
                output
                    .status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".into())
            )));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let key = stdout.trim();
        if key.is_empty() {
            return Err(ProviderError::Auth(format!(
                "auth_command for provider '{}' produced no credentials",
                model.provider
            )));
        }
        return Ok(Some(key.to_string()));
    }
    Err(ProviderError::Auth(format!(
        "no credentials for provider '{}': set {} or configure auth_command/auth=\"none\"",
        model.provider, env_name
    )))
}

/// Resolve a model reference against user config, verified endpoint settings,
/// and the cached/bundled models.dev catalog (in that order).
pub async fn resolve_model(
    cfg: &Config,
    paths: &XdgPaths,
    model_ref: &str,
) -> anyhow::Result<ResolvedModel> {
    let (provider, model) = parse_model_ref(model_ref, cfg);
    let full_id = format!("{provider}/{model}");
    let pcfg = cfg.providers.get(&provider).cloned().unwrap_or_default();
    let base_url = pcfg
        .base_url
        .clone()
        .or_else(|| default_base_url(&provider).map(|s| s.to_string()))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "provider '{}' has no base_url; set [providers.{}] base_url",
                provider,
                provider
            )
        })?;
    let api = pcfg.api.clone().unwrap_or_else(|| {
        if provider == "deepseek" {
            "deepseek".into()
        } else {
            "openai".into()
        }
    });

    // 3. Catalog (lowest precedence). Skip parsing the large bundled snapshot
    // when higher-precedence user/endpoint config already supplies a context
    // limit (keeps offline/mock runs fast and deterministic).
    let higher_has_context = [
        cfg.models.overrides.get(&full_id),
        cfg.models.overrides.get(&model),
        pcfg.models.get(&model),
    ]
    .iter()
    .flatten()
    .any(|mi| mi.context_limit.is_some())
        || pcfg.context_limit.is_some();
    let (mut info, catalog_source) = if higher_has_context {
        (ModelInfo::default(), "config-override".to_string())
    } else {
        let catalog = load_catalog(paths, cfg.models.refresh_hours, &cfg.models.catalog).await;
        (
            catalog
                .lookup(&provider, &model)
                .cloned()
                .unwrap_or_default(),
            catalog.source.clone(),
        )
    };
    let catalog_error = catalog_source == "empty";

    // 2. Verified endpoint-specific settings
    if let Some(mi) = pcfg.models.get(&model) {
        info.overlay(mi);
    }
    let provider_level = ModelInfo {
        context_limit: pcfg.context_limit,
        max_output: pcfg.max_output,
        input_cost: pcfg.input_cost,
        output_cost: pcfg.output_cost,
        cache_read_cost: pcfg.cache_read_cost,
        native_compaction: pcfg.native_compaction,
        verified: pcfg.verified,
        reasoning: None,
        interleaved_reasoning: None,
    };
    info.overlay(&provider_level);

    // 1. User config overrides (highest precedence)
    if let Some(mi) = cfg.models.overrides.get(&full_id) {
        info.overlay(mi);
    }
    if let Some(mi) = cfg.models.overrides.get(&model) {
        info.overlay(mi);
    }

    let context_limit = info.context_limit.ok_or_else(|| {
        anyhow::anyhow!(
            "context limit is unknown for model '{}' (catalog source: {}); configure [models.overrides.\"{}\"] context_limit (or [providers.{}] context_limit){}",
            full_id,
            catalog_source,
            full_id,
            provider,
            if catalog_error { " — bundled catalog failed to load" } else { "" }
        )
    })?;
    let native_allowed = info.native_compaction == Some(true) && info.verified == Some(true);
    let send_reasoning = pcfg.send_reasoning_content.unwrap_or_else(|| {
        info.interleaved_reasoning.unwrap_or(false) || provider == "deepseek" || api == "deepseek"
    });
    let auth = pcfg.auth.clone().unwrap_or_else(|| "api_key".into());
    let api_key_env = pcfg.api_key_env.clone();
    // OpenCode Go reasoning routes default to explicit thinking + high effort
    // (matching the verified endpoint behavior used by Pi/Freehand); users can
    // override any field in [providers.opencode-go].
    let opencode_reasoning = (provider == "opencode-go"
        || base_url.contains("opencode.ai/inference/go"))
        && info.reasoning == Some(true);
    let thinking = pcfg
        .thinking
        .or(if opencode_reasoning { Some(true) } else { None });
    let reasoning_effort = pcfg.reasoning_effort.clone().or_else(|| {
        if opencode_reasoning {
            Some("high".to_string())
        } else {
            None
        }
    });
    let max_tokens = pcfg.max_tokens.or_else(|| {
        if opencode_reasoning {
            info.max_output.and_then(|v| u64::try_from(v).ok())
        } else {
            None
        }
    });
    Ok(ResolvedModel {
        provider,
        model,
        full_id,
        base_url,
        api,
        context_limit,
        max_output: info.max_output,
        input_cost: info.input_cost,
        output_cost: info.output_cost,
        cache_read_cost: info.cache_read_cost,
        native_compaction: native_allowed,
        verified: info.verified.unwrap_or(false),
        reasoning: info.reasoning,
        api_key_env,
        auth,
        auth_command: pcfg.auth_command,
        headers: pcfg.headers,
        send_reasoning_content: send_reasoning,
        reasoning_effort,
        thinking,
        max_tokens,
    })
}

/// Helper used by tests and debugging: resolve provider config defaults.
pub fn provider_defaults(provider: &str) -> Option<(&'static str, String)> {
    default_base_url(provider).map(|u| (u, default_api_key_env(provider)))
}

#[allow(dead_code)]
fn _pcfg_used(_: &ProviderConfig) {}
