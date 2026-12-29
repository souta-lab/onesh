//! `search` CLI: calls a configured provider search API independently of the
//! main conversation. When unconfigured it returns the reason as an error; the
//! main conversation's fixed prompt/tool definitions are never modified.

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::time::Duration;

use crate::config::{Config, SearchConfig};

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

impl SearchHit {
    pub fn render(&self, index: usize) -> String {
        format!(
            "{}. {}\n   {}\n   {}",
            index + 1,
            if self.title.is_empty() {
                "(untitled)"
            } else {
                &self.title
            },
            self.url,
            self.snippet.replace('\n', " ")
        )
    }
}

pub async fn search(query: &str, cfg: &Config) -> Result<Vec<SearchHit>> {
    let q = query.trim();
    if q.is_empty() {
        return Err(anyhow!("usage: search <query>"));
    }
    let sc = cfg.search.clone().ok_or_else(|| {
        anyhow!(
            "search is not configured: add a [search] section to config.toml (provider/base_url/api_key_env)"
        )
    })?;
    run_search(q, &sc).await
}

async fn run_search(query: &str, sc: &SearchConfig) -> Result<Vec<SearchHit>> {
    let provider = sc.provider.clone().unwrap_or_else(|| "tavily".to_string());
    let (default_url, auth_header) = match provider.as_str() {
        "tavily" => ("https://api.tavily.com/search", "bearer"),
        "brave" => (
            "https://api.search.brave.com/res/v1/web/search",
            "x-subscription",
        ),
        other => {
            return Err(anyhow!(
                "unsupported search provider '{other}' (supported: tavily, brave)"
            ))
        }
    };
    let base_url = sc
        .base_url
        .clone()
        .unwrap_or_else(|| default_url.to_string());
    let max_results = sc.max_results.unwrap_or(5).max(1);
    let auth_mode = sc.auth.clone().unwrap_or_else(|| "api_key".to_string());
    let api_key = if auth_mode == "none" {
        None
    } else {
        let env_name = sc
            .api_key_env
            .clone()
            .unwrap_or_else(|| match provider.as_str() {
                "brave" => "BRAVE_API_KEY".to_string(),
                _ => "TAVILY_API_KEY".to_string(),
            });
        let key = std::env::var(&env_name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        match key {
            Some(k) => Some(k),
            None => {
                return Err(anyhow!(
                    "search provider '{}' is not configured: set {} (or configure auth=\"none\" for a local endpoint)",
                    provider,
                    env_name
                ))
            }
        }
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()?;
    let resp = match provider.as_str() {
        "tavily" => {
            let mut req = client.post(&base_url).json(&json!({
                "query": query,
                "max_results": max_results,
            }));
            if let Some(k) = &api_key {
                req = req.bearer_auth(k);
            }
            req.send().await
        }
        "brave" => {
            let mut req = client
                .get(&base_url)
                .query(&[("q", query), ("count", &max_results.to_string())]);
            if let Some(k) = &api_key {
                if auth_header == "x-subscription" {
                    req = req.header("X-Subscription-Token", k);
                }
            }
            req.send().await
        }
        _ => unreachable!(),
    };
    let resp = resp.map_err(|e| {
        if e.is_timeout() {
            anyhow!("search request timed out")
        } else if e.is_connect() {
            anyhow!("search request connection failed")
        } else {
            anyhow!("search request failed")
        }
    })?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        let excerpt: String = text.chars().take(300).collect();
        return Err(anyhow!(
            "search provider returned HTTP {}: {}",
            status.as_u16(),
            excerpt
        ));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| anyhow!("invalid search response JSON: {e}"))?;
    let hits = parse_hits(&provider, &body, max_results);
    if hits.is_empty() {
        return Err(anyhow!("search returned no results"));
    }
    Ok(hits)
}

fn parse_hits(provider: &str, body: &Value, max_results: usize) -> Vec<SearchHit> {
    let mut out = Vec::new();
    match provider {
        "tavily" => {
            if let Some(arr) = body.get("results").and_then(|v| v.as_array()) {
                for r in arr.iter().take(max_results) {
                    out.push(SearchHit {
                        title: r
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        url: r
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        snippet: r
                            .get("content")
                            .or_else(|| r.get("snippet"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    });
                }
            }
        }
        "brave" => {
            if let Some(arr) = body
                .get("web")
                .and_then(|w| w.get("results"))
                .and_then(|v| v.as_array())
            {
                for r in arr.iter().take(max_results) {
                    out.push(SearchHit {
                        title: r
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        url: r
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        snippet: r
                            .get("description")
                            .or_else(|| r.get("snippet"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                    });
                }
            }
        }
        _ => {}
    }
    out
}

const SEARCH_HELP: &str = "\
Usage: search <query...>
  -h, --help    Show this help

Search uses the [search] section of config.toml (provider, base_url, api_key_env).
Supported providers: tavily, brave.";

pub async fn run_search_cli(query_parts: &[String]) -> i32 {
    if query_parts
        .first()
        .map(|a| a == "-h" || a == "--help")
        .unwrap_or(false)
    {
        println!("{SEARCH_HELP}");
        return 0;
    }
    let query = query_parts.join(" ");
    if query.trim().is_empty() {
        eprintln!("usage: search <query>");
        return 2;
    }
    let paths = crate::paths::XdgPaths::from_env();
    let cfg_path = std::env::var_os("ONESH_CONFIG")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| paths.config_file());
    let cfg = match Config::load(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("search: failed to load config: {e}");
            return 1;
        }
    };
    match search(&query, &cfg).await {
        Ok(hits) => {
            for (i, h) in hits.iter().enumerate() {
                if i > 0 {
                    println!();
                }
                println!("{}", h.render(i));
            }
            0
        }
        Err(e) => {
            eprintln!("search: {e}");
            2
        }
    }
}
