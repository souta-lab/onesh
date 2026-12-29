use anyhow::Result;
use std::env;
use std::path::PathBuf;

use crate::util::{ensure_dir_mode, workspace_hash};

/// XDG base directories for OneSH, resolved from the environment on each construction.
#[derive(Clone, Debug)]
pub struct XdgPaths {
    pub config: PathBuf,
    pub data: PathBuf,
    pub state: PathBuf,
    pub cache: PathBuf,
}

fn non_empty(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

impl XdgPaths {
    pub fn from_env() -> Self {
        let home = home_dir();
        Self {
            config: non_empty("XDG_CONFIG_HOME")
                .unwrap_or_else(|| home.join(".config"))
                .join("onesh"),
            data: non_empty("XDG_DATA_HOME")
                .unwrap_or_else(|| home.join(".local/share"))
                .join("onesh"),
            state: non_empty("XDG_STATE_HOME")
                .unwrap_or_else(|| home.join(".local/state"))
                .join("onesh"),
            cache: non_empty("XDG_CACHE_HOME")
                .unwrap_or_else(|| home.join(".cache"))
                .join("onesh"),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config.join("config.toml")
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.data.join("bin")
    }

    pub fn bundles_dir(&self) -> PathBuf {
        self.data.join("bundles")
    }

    pub fn sessions_root(&self) -> PathBuf {
        self.state.join("sessions")
    }

    pub fn session_dir_for_workspace(&self, workspace_root: &std::path::Path) -> PathBuf {
        self.sessions_root().join(workspace_hash(workspace_root))
    }

    pub fn session_file(&self, workspace_root: &std::path::Path, session_id: &str) -> PathBuf {
        self.session_dir_for_workspace(workspace_root)
            .join(format!("{session_id}.jsonl"))
    }

    pub fn session_logs_dir(&self, session_id: &str) -> PathBuf {
        self.state.join("logs").join(session_id)
    }

    pub fn artifacts_dir(&self, session_id: &str) -> PathBuf {
        self.cache.join("artifacts").join(session_id)
    }

    pub fn tmp_root(&self) -> PathBuf {
        self.cache.join("tmp")
    }

    pub fn models_dir(&self) -> PathBuf {
        self.cache.join("models")
    }

    pub fn history_file(&self) -> PathBuf {
        self.state.join("history").join("history.jsonl")
    }

    pub fn ensure_base_dirs(&self) -> Result<()> {
        ensure_dir_mode(&self.data, 0o700)?;
        ensure_dir_mode(&self.bin_dir(), 0o700)?;
        ensure_dir_mode(&self.bundles_dir(), 0o700)?;
        ensure_dir_mode(&self.state, 0o700)?;
        ensure_dir_mode(&self.sessions_root(), 0o700)?;
        ensure_dir_mode(&self.cache, 0o700)?;
        ensure_dir_mode(&self.models_dir(), 0o700)?;
        ensure_dir_mode(&self.tmp_root(), 0o700)?;
        Ok(())
    }
}
