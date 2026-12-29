//! Model catalog: bundled models.dev snapshot, optional periodic refresh.
//!
//! Refresh failures never break model resolution: the previous cached version
//! (or the bundled snapshot) stays in use.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use crate::config::ModelInfo;
use crate::paths::XdgPaths;
use crate::util::{atomic_write, now_unix_secs};

const BUNDLED_ZST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/models.dev.json.zst"));
pub const SNAPSHOT_SHA256: &str = env!("ONESH_MODELS_SNAPSHOT_SHA256");
pub const SNAPSHOT_DATE: &str = "2026-12-28";

#[derive(Debug, Deserialize)]
struct RawProvider {
    #[serde(default)]
    models: HashMap<String, RawModel>,
}

#[derive(Debug, Deserialize)]
struct RawModel {
    #[serde(default)]
    limit: RawLimit,
    #[serde(default)]
    cost: RawCost,
    #[serde(default)]
    reasoning: bool,
    #[serde(default)]
    interleaved: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, Default)]
struct RawLimit {
    #[serde(default)]
    context: Option<usize>,
    #[serde(default)]
    output: Option<usize>,
}

#[derive(Debug, Deserialize, Default)]
struct RawCost {
    #[serde(default)]
    input: Option<f64>,
    #[serde(default)]
    output: Option<f64>,
    #[serde(default)]
    cache_read: Option<f64>,
}

type ModelCatalog = HashMap<String, HashMap<String, ModelInfo>>;

fn parse_catalog(bytes: &[u8]) -> Result<ModelCatalog> {
    let raw: HashMap<String, RawProvider> =
        serde_json::from_slice(bytes).context("parsing models.dev catalog")?;
    let mut out = HashMap::with_capacity(raw.len());
    for (provider, p) in raw {
        let mut models = HashMap::with_capacity(p.models.len());
        for (id, m) in p.models {
            models.insert(
                id,
                ModelInfo {
                    context_limit: m.limit.context,
                    max_output: m.limit.output,
                    input_cost: m.cost.input,
                    output_cost: m.cost.output,
                    cache_read_cost: m.cost.cache_read,
                    native_compaction: None,
                    verified: None,
                    reasoning: Some(m.reasoning),
                    interleaved_reasoning: parse_interleaved(m.interleaved.as_ref()),
                },
            );
        }
        out.insert(provider, models);
    }
    Ok(out)
}

/// models.dev encodes `interleaved` either as a boolean or as `{field: ...}`.
fn parse_interleaved(v: Option<&serde_json::Value>) -> Option<bool> {
    match v {
        Some(serde_json::Value::Bool(b)) => Some(*b),
        Some(serde_json::Value::Object(o)) => {
            let field = o.get("field").and_then(|f| f.as_str());
            match field {
                Some(f) => Some(f == "reasoning_content"),
                None => Some(true),
            }
        }
        _ => None,
    }
}

fn bundled_bytes() -> Result<Vec<u8>> {
    let mut decoder = zstd::stream::decode_all(BUNDLED_ZST)
        .context("decompressing bundled models.dev catalog")?;
    if decoder.is_empty() {
        return Err(anyhow!("bundled catalog is empty"));
    }
    Ok(std::mem::take(&mut decoder))
}

static BUNDLED: LazyLock<Result<ModelCatalog, String>> = LazyLock::new(|| {
    bundled_bytes()
        .and_then(|b| parse_catalog(&b))
        .map_err(|e| format!("{e:#}"))
});

fn bundled_catalog() -> Result<&'static ModelCatalog> {
    match &*BUNDLED {
        Ok(c) => Ok(c),
        Err(e) => Err(anyhow!("bundled catalog unavailable: {e}")),
    }
}

pub fn bundled_provider_for_model(model: &str) -> Option<String> {
    let cat = bundled_catalog().ok()?;
    let mut found = cat
        .iter()
        .filter(|(_, models)| models.contains_key(model))
        .map(|(p, _)| p.clone())
        .collect::<Vec<_>>();
    found.sort();
    // Prefer well-known providers when the same id exists in multiple catalogs.
    for pref in ["deepseek", "openai", "anthropic", "openrouter", "google"] {
        if found.iter().any(|p| p == pref) {
            return Some(pref.to_string());
        }
    }
    found.into_iter().next()
}

pub fn bundled_lookup(provider: &str, model: &str) -> Result<Option<ModelInfo>> {
    let cat = bundled_catalog()?;
    Ok(cat.get(provider).and_then(|m| m.get(model)).cloned())
}

fn cache_json_path(paths: &XdgPaths) -> std::path::PathBuf {
    paths.models_dir().join("models.dev.json")
}

fn cache_meta_path(paths: &XdgPaths) -> std::path::PathBuf {
    paths.models_dir().join("models.dev.meta")
}

fn read_meta(paths: &XdgPaths) -> Option<(u64, String)> {
    let text = std::fs::read_to_string(cache_meta_path(paths)).ok()?;
    let mut lines = text.lines();
    let ts = lines.next()?.trim().parse::<u64>().ok()?;
    let hash = lines.next().unwrap_or("").trim().to_string();
    Some((ts, hash))
}

fn read_cached_catalog(paths: &XdgPaths) -> Option<ModelCatalog> {
    let bytes = std::fs::read(cache_json_path(paths)).ok()?;
    parse_catalog(&bytes).ok()
}

pub struct CatalogView {
    pub source: String,
    providers: ModelCatalog,
}

impl CatalogView {
    pub fn lookup(&self, provider: &str, model: &str) -> Option<&ModelInfo> {
        self.providers.get(provider).and_then(|m| m.get(model))
    }
}

/// Load the catalog view: refreshed cache if fresh, otherwise bundled snapshot
/// (with a refresh attempt that preserves the current version on failure).
pub async fn load_catalog(paths: &XdgPaths, refresh_hours: u32, catalog_name: &str) -> CatalogView {
    if catalog_name != "models.dev" {
        // Unknown catalog names fall back to bundled data.
        if let Ok(cat) = bundled_catalog() {
            return CatalogView {
                source: format!("bundled:{catalog_name}->models.dev"),
                providers: cat.clone(),
            };
        }
    }
    let meta = read_meta(paths);
    let now = now_unix_secs();
    let refresh_secs = refresh_hours as u64 * 3600;
    let fresh = meta
        .as_ref()
        .map(|(ts, _)| refresh_hours > 0 && now.saturating_sub(*ts) < refresh_secs)
        .unwrap_or(false);

    if fresh {
        if let Some(cached) = read_cached_catalog(paths) {
            return CatalogView {
                source: "cache:fresh".into(),
                providers: cached,
            };
        }
    }

    // Refresh runs in the background when due so startup never waits on the
    // network; failures keep the current cached/bundled version.
    let stale = meta.as_ref().map(|_| !fresh).unwrap_or(true);
    if refresh_hours > 0 && stale {
        if let Some(paths_clone) = Some(paths.clone()) {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = refresh_catalog_into_cache(&paths_clone).await;
                });
            }
        }
    }

    if let Some(cached) = read_cached_catalog(paths) {
        return CatalogView {
            source: if fresh {
                "cache:fresh".into()
            } else {
                "cache:stale".into()
            },
            providers: cached,
        };
    }
    match bundled_catalog() {
        Ok(cat) => CatalogView {
            source: format!("bundled:{}", SNAPSHOT_DATE),
            providers: cat.clone(),
        },
        Err(_) => CatalogView {
            source: "empty".into(),
            providers: HashMap::new(),
        },
    }
}

/// Fetch, validate, and atomically store a refreshed catalog. Returns the
/// source URL on success; on any failure the existing cache is left untouched.
pub async fn refresh_catalog_into_cache(paths: &XdgPaths) -> Result<String> {
    let (bytes, source) = fetch_catalog().await?;
    parse_catalog(&bytes).context("validating refreshed catalog")?;
    crate::util::ensure_dir_mode(&paths.models_dir(), 0o700)?;
    atomic_write(&cache_json_path(paths), &bytes, 0o600)?;
    let now = now_unix_secs();
    let meta_text = format!("{now}\n{}\n", crate::util::sha256_hex(&bytes));
    atomic_write(&cache_meta_path(paths), meta_text.as_bytes(), 0o600)?;
    Ok(source)
}

/// Test/CLI helper: force a refresh now and report the outcome.
pub async fn refresh_catalog_now(paths: &XdgPaths) -> Result<String> {
    refresh_catalog_into_cache(paths).await
}

async fn fetch_catalog() -> Result<(Vec<u8>, String)> {
    let url = std::env::var("ONESH_MODELS_URL")
        .unwrap_or_else(|_| "https://models.dev/api.json".to_string());
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()?;
    let resp = client.get(&url).send().await?;
    if !resp.status().is_success() {
        return Err(anyhow!("catalog fetch failed: HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().await?.to_vec();
    Ok((bytes, url))
}

/// Look up bundled metadata without refreshing, useful for tests/sync callers.
pub fn bundled_model_info(provider: &str, model: &str) -> Option<ModelInfo> {
    bundled_lookup(provider, model).ok().flatten()
}

/// Ensure cache directory exists (used before refresh writes).
pub fn ensure_model_cache(paths: &XdgPaths) -> Result<()> {
    std::fs::create_dir_all(paths.models_dir())
        .with_context(|| format!("creating {}", paths.models_dir().display()))
}

#[allow(dead_code)]
fn _unused(_: &Path) {}
