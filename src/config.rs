use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub model: Option<String>,
    pub agent: AgentConfig,
    pub goal: GoalConfig,
    pub compact: CompactConfig,
    pub models: ModelsConfig,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub search: Option<SearchConfig>,
    pub tools: ToolsConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    pub depth: u32,
    pub concurrency: usize,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            depth: 1,
            concurrency: 10,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalConfig {
    pub judge: String,
    pub max_resumes: u32,
    pub stagnation_limit: u32,
}

impl Default for GoalConfig {
    fn default() -> Self {
        Self {
            judge: "inherit".into(),
            max_resumes: 10,
            stagnation_limit: 3,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactConfig {
    pub strategy: String,
    pub threshold: f64,
    pub reserve_tokens: usize,
    pub keep_recent_tokens: usize,
}

impl Default for CompactConfig {
    fn default() -> Self {
        Self {
            strategy: "auto".into(),
            threshold: 0.85,
            reserve_tokens: 16384,
            keep_recent_tokens: 32768,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelsConfig {
    pub catalog: String,
    pub refresh_hours: u32,
    pub overrides: BTreeMap<String, ModelInfo>,
}

impl Default for ModelsConfig {
    fn default() -> Self {
        Self {
            catalog: "models.dev".into(),
            refresh_hours: 24,
            overrides: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct ModelInfo {
    pub context_limit: Option<usize>,
    pub max_output: Option<usize>,
    pub input_cost: Option<f64>,
    pub output_cost: Option<f64>,
    pub cache_read_cost: Option<f64>,
    pub native_compaction: Option<bool>,
    pub verified: Option<bool>,
    pub reasoning: Option<bool>,
    /// Provider returns/expects assistant reasoning under `reasoning_content`.
    pub interleaved_reasoning: Option<bool>,
}

impl ModelInfo {
    pub fn overlay(&mut self, other: &ModelInfo) {
        if other.context_limit.is_some() {
            self.context_limit = other.context_limit;
        }
        if other.max_output.is_some() {
            self.max_output = other.max_output;
        }
        if other.input_cost.is_some() {
            self.input_cost = other.input_cost;
        }
        if other.output_cost.is_some() {
            self.output_cost = other.output_cost;
        }
        if other.cache_read_cost.is_some() {
            self.cache_read_cost = other.cache_read_cost;
        }
        if other.native_compaction.is_some() {
            self.native_compaction = other.native_compaction;
        }
        if other.verified.is_some() {
            self.verified = other.verified;
        }
        if other.reasoning.is_some() {
            self.reasoning = other.reasoning;
        }
        if other.interleaved_reasoning.is_some() {
            self.interleaved_reasoning = other.interleaved_reasoning;
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProviderConfig {
    pub base_url: Option<String>,
    /// "openai" / "openai-compatible" / "deepseek".
    pub api: Option<String>,
    pub api_key_env: Option<String>,
    /// "api_key" (default) or "none" for local unauthenticated endpoints.
    pub auth: Option<String>,
    pub auth_command: Option<Vec<String>>,
    pub context_limit: Option<usize>,
    pub max_output: Option<usize>,
    pub native_compaction: Option<bool>,
    pub input_cost: Option<f64>,
    pub output_cost: Option<f64>,
    pub cache_read_cost: Option<f64>,
    pub verified: Option<bool>,
    pub headers: BTreeMap<String, String>,
    /// Re-send assistant `reasoning_content` on later turns (required by some
    /// DeepSeek thinking routes; off by default for generic OpenAI endpoints).
    pub send_reasoning_content: Option<bool>,
    /// Optional reasoning effort forwarded in the request body.
    pub reasoning_effort: Option<String>,
    /// Optional DeepSeek-style thinking toggle (`{"thinking":{"type":...}}`).
    pub thinking: Option<bool>,
    /// Optional `max_tokens` forwarded in the request body.
    pub max_tokens: Option<u64>,
    /// Per-model settings verified against this specific endpoint.
    pub models: BTreeMap<String, ModelInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolsConfig {
    pub max_output_bytes: usize,
    /// Default per-command timeout in seconds; 0 disables it. A bash call's
    /// optional `timeout_s` overrides this value (1-86400 seconds).
    pub command_timeout_secs: u64,
    pub max_retries: u32,
    /// Append a compact `[m]` status meter to each tool result.
    pub status_meter: bool,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            max_output_bytes: 32768,
            command_timeout_secs: 120,
            max_retries: 2,
            status_meter: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SearchConfig {
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub auth: Option<String>,
    pub max_results: Option<usize>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let cfg: Config =
            toml::from_str(&text).with_context(|| format!("parsing config {}", path.display()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if !(0.0 < self.compact.threshold && self.compact.threshold <= 1.0) {
            return Err(anyhow!(
                "compact.threshold must be in (0, 1], got {}",
                self.compact.threshold
            ));
        }
        if self.compact.strategy != "auto"
            && self.compact.strategy != "summary"
            && self.compact.strategy != "native"
        {
            return Err(anyhow!(
                "compact.strategy must be auto, summary, or native, got {}",
                self.compact.strategy
            ));
        }
        if self.agent.concurrency == 0 {
            return Err(anyhow!("agent.concurrency must be >= 1"));
        }
        Ok(())
    }
}

/// Fully resolved model target (provider + model id + endpoint + limits/pricing).
#[derive(Clone, Debug)]
pub struct ResolvedModel {
    pub provider: String,
    pub model: String,
    pub full_id: String,
    pub base_url: String,
    pub api: String,
    pub context_limit: usize,
    pub max_output: Option<usize>,
    pub input_cost: Option<f64>,
    pub output_cost: Option<f64>,
    pub cache_read_cost: Option<f64>,
    pub native_compaction: bool,
    pub verified: bool,
    pub reasoning: Option<bool>,
    pub api_key_env: Option<String>,
    pub auth: String,
    pub auth_command: Option<Vec<String>>,
    pub headers: BTreeMap<String, String>,
    pub send_reasoning_content: bool,
    pub reasoning_effort: Option<String>,
    pub thinking: Option<bool>,
    pub max_tokens: Option<u64>,
}

pub fn default_base_url(provider: &str) -> Option<&'static str> {
    match provider {
        "deepseek" => Some("https://api.deepseek.com"),
        "opencode-go" => Some("https://opencode.ai/inference/go/openai/v1"),
        "opencode" => Some("https://opencode.ai/inference/openai/v1"),
        "openai" => Some("https://api.openai.com/v1"),
        "openrouter" => Some("https://openrouter.ai/api/v1"),
        "groq" => Some("https://api.groq.com/openai/v1"),
        "mistral" => Some("https://api.mistral.ai/v1"),
        "xai" => Some("https://api.x.ai/v1"),
        _ => None,
    }
}

pub fn default_api_key_env(provider: &str) -> String {
    match provider {
        "opencode" | "opencode-go" => return "OPENCODE_API_KEY".to_string(),
        "google" => return "GEMINI_API_KEY".to_string(),
        "xai" => return "XAI_API_KEY".to_string(),
        _ => {}
    }
    format!(
        "{}_API_KEY",
        provider
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            })
            .collect::<String>()
    )
}

/// Split a model reference into (provider, model). Bare model ids resolve against
/// the default provider (deepseek if present, else the sole configured provider).
pub fn parse_model_ref(model_ref: &str, cfg: &Config) -> (String, String) {
    if let Some((p, m)) = model_ref.split_once('/') {
        if !p.is_empty() && !m.is_empty() {
            return (p.to_string(), m.to_string());
        }
    }
    if cfg.providers.contains_key("deepseek") {
        return ("deepseek".into(), model_ref.to_string());
    }
    if cfg.providers.len() == 1 {
        if let Some((p, _)) = cfg.providers.iter().next() {
            return (p.clone(), model_ref.to_string());
        }
    }
    // Look for catalog provider containing this model id.
    if let Some(p) = crate::catalog::bundled_provider_for_model(model_ref) {
        return (p, model_ref.to_string());
    }
    ("openai".into(), model_ref.to_string())
}
