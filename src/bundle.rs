//! Bundled CLI extraction and distribution support.
//!
//! External CLIs (rg, fd, jq, ast-grep, sd) are pinned in `bundle.toml`,
//! compressed with zstd at build time, and embedded into the single `onesh`
//! executable. Internal CLIs (agent, instructions, search) are bundled through
//! the same extraction path as copies/hardlinks of the running executable.
//!
//! First use extracts into a versioned, user-private directory under
//! `$XDG_DATA_HOME/onesh/bundles/<bundle-id>/`:
//! * concurrent starts are serialized with an exclusive lock;
//! * files are written into a temporary directory, hash-verified, marked
//!   complete, and atomically renamed into place;
//! * old bundle directories are left untouched so running sessions that hold
//!   the old bin directory path keep using their version.

use anyhow::{anyhow, Context, Result};
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::paths::XdgPaths;
use crate::util::{ensure_dir_mode, random_hex, sha256_hex, FileLock};

pub struct BundledAsset {
    pub name: &'static str,
    pub version: &'static str,
    pub sha256: &'static str,
    pub source: &'static str,
    pub license: &'static str,
    pub compressed: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/bundled.rs"));

pub const INTERNAL_CLIS: &[&str] = &["agent", "instructions", "search"];

#[derive(Debug, Clone)]
pub struct BundleInstall {
    pub bundle_id: String,
    pub bin_dir: PathBuf,
    pub bundle_dir: PathBuf,
    pub extracted: bool,
}

impl BundleInstall {
    pub fn path_for(&self, cli: &str) -> PathBuf {
        self.bin_dir.join(cli)
    }
}

/// Return the installed bin directory for this binary's embedded bundle.
pub fn ensure_bundle(paths: &XdgPaths) -> Result<BundleInstall> {
    ensure_bundle_with_exe(paths, None)
}

/// Like `ensure_bundle`, optionally copying a specific executable into the
/// bundle's bin directory (tests/CI use this to prepare a shared fixture).
pub fn ensure_bundle_with_exe(
    paths: &XdgPaths,
    exe_override: Option<&Path>,
) -> Result<BundleInstall> {
    ensure_dir_mode(&paths.bundles_dir(), 0o700)?;
    let lock_path = paths.bundles_dir().join(".lock");
    let _lock = FileLock::exclusive(&lock_path)
        .with_context(|| "locking bundle directory for extraction")?;
    let bundle_dir = paths.bundles_dir().join(BUNDLE_ID);
    let bin_dir = bundle_dir.join("bin");
    let marker = bundle_dir.join(".complete");
    if marker.is_file() {
        return Ok(BundleInstall {
            bundle_id: BUNDLE_ID.to_string(),
            bin_dir,
            bundle_dir,
            extracted: false,
        });
    }

    let tmp_dir = paths
        .bundles_dir()
        .join(format!(".tmp-{}-{}", BUNDLE_ID, random_hex(4)));
    if tmp_dir.exists() {
        let _ = fs::remove_dir_all(&tmp_dir);
    }
    ensure_dir_mode(&tmp_dir, 0o700)?;
    ensure_dir_mode(&tmp_dir.join("bin"), 0o700)?;

    // Install the running executable itself first, then internal CLI hardlinks.
    let current_exe = match exe_override {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe()
            .context("resolving current executable path for bundle extraction")?,
    };
    let copied_exe = tmp_dir.join("bin").join("onesh");
    fs::copy(&current_exe, &copied_exe)
        .with_context(|| format!("copying {} to bundle dir", current_exe.display()))?;
    fs::set_permissions(&copied_exe, fs::Permissions::from_mode(0o755))?;
    for cli in INTERNAL_CLIS {
        let dest = tmp_dir.join("bin").join(cli);
        fs::hard_link(&copied_exe, &dest).or_else(|_| fs::copy(&copied_exe, &dest).map(|_| ()))?;
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
    }

    // External assets: decompress, verify pinned hash, write executable.
    for asset in BUNDLED_ASSETS {
        let raw = zstd::stream::decode_all(asset.compressed)
            .with_context(|| format!("decompressing bundled {}", asset.name))?;
        let actual = sha256_hex(&raw);
        if actual != asset.sha256 {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(anyhow!(
                "bundled asset {} hash mismatch: expected {}, got {}",
                asset.name,
                asset.sha256,
                actual
            ));
        }
        let dest = tmp_dir.join("bin").join(asset.name);
        let mut f =
            File::create(&dest).with_context(|| format!("writing bundled {}", asset.name))?;
        f.write_all(&raw)?;
        f.sync_all().ok();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
    }

    let marker_text = format!(
        "bundle_id={BUNDLE_ID}\ntarget={BUNDLE_TARGET}\nassets={}\n",
        BUNDLED_ASSETS.len()
    );
    fs::write(tmp_dir.join(".complete"), marker_text)?;

    // Atomic switch. If another process installed it (shouldn't happen under the
    // lock, but be defensive), discard our temp copy and use the existing one.
    match fs::rename(&tmp_dir, &bundle_dir) {
        Ok(()) => {}
        Err(_) if bundle_dir.join(".complete").is_file() => {
            let _ = fs::remove_dir_all(&tmp_dir);
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(e).with_context(|| {
                format!("atomically installing bundle into {}", bundle_dir.display())
            });
        }
    }
    Ok(BundleInstall {
        bundle_id: BUNDLE_ID.to_string(),
        bin_dir,
        bundle_dir,
        extracted: true,
    })
}

/// Return metadata for the embedded bundle (used by --version / diagnostics).
pub fn embedded_manifest() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    BUNDLED_ASSETS
        .iter()
        .map(|a| (a.name, a.version, a.sha256, a.license))
        .collect()
}

pub fn bundle_id() -> &'static str {
    BUNDLE_ID
}

/// Locate the binary for an internal CLI when invoked via argv[0] or PATH.
pub fn cli_alias_from_argv0(argv0: &Path) -> Option<String> {
    let name = argv0.file_name()?.to_str()?;
    match name {
        "onesh" => None,
        other => Some(other.to_string()),
    }
}

pub fn license_summary() -> String {
    let mut s = String::new();
    s.push_str("OneSH v0.1 bundled third-party components:\n");
    for a in BUNDLED_ASSETS {
        s.push_str(&format!(
            "- {} {} ({}) — {}\n  source: {}\n  sha256: {}\n",
            a.name, a.version, a.license, "", a.source, a.sha256
        ));
    }
    s.push_str("- Internal CLIs compiled into onesh: agent, instructions, search\n");
    s
}

#[allow(dead_code)]
fn _unused(_: &Path) {}
