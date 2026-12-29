//! `instructions` CLI: collect AGENTS.md files for target paths.
//!
//! For each target, the project root is the nearest Git root (`.git`), or the
//! Workspace Root when the target is inside it and not in Git. Instructions are
//! read from that root down to the target directory only; files above the
//! project root or in sibling directories are never loaded. Common instructions
//! for multiple paths are emitted once with their source path.

use anyhow::{anyhow, Result};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::util::{canonical_or_normalized, normalize_abs};

pub fn workspace_root_from_env() -> PathBuf {
    std::env::var_os("ONESH_ROOT")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")))
}

/// Determine the existing directory from which project-root detection starts.
/// For a new (non-existent) file path, the nearest existing ancestor directory
/// is used.
pub fn nearest_existing_dir(target: &Path) -> Result<PathBuf> {
    let abs = normalize_abs(target);
    if abs.is_dir() {
        return Ok(canonical_or_normalized(&abs));
    }
    if abs.is_file() {
        let parent = abs.parent().unwrap_or(Path::new("/"));
        return Ok(canonical_or_normalized(parent));
    }
    // Non-existent path: walk up until an existing entry is found.
    let mut cur = abs.clone();
    loop {
        if cur.exists() {
            if cur.is_dir() {
                return Ok(canonical_or_normalized(&cur));
            }
            let parent = cur.parent().unwrap_or(Path::new("/"));
            return Ok(canonical_or_normalized(parent));
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent.to_path_buf(),
            _ => return Err(anyhow!("cannot resolve path {}", target.display())),
        }
    }
}

/// Find the project root for a target directory: nearest `.git` ancestor,
/// otherwise Workspace Root if the target is inside it, otherwise the target dir.
pub fn project_root_for(target_dir: &Path, workspace_root: &Path) -> PathBuf {
    let target_canon = canonical_or_normalized(target_dir);
    let workspace_canon = canonical_or_normalized(workspace_root);
    let mut cur = target_canon.clone();
    loop {
        if cur.join(".git").exists() {
            return cur;
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent.to_path_buf(),
            _ => break,
        }
    }
    if target_canon.starts_with(&workspace_canon) {
        workspace_canon
    } else {
        target_canon
    }
}

/// Collect applicable AGENTS.md paths in root-to-target order (deduplicated).
pub fn collect_for_path(target: &Path, workspace_root: &Path) -> Result<Vec<PathBuf>> {
    let target_dir = nearest_existing_dir(target)?;
    let root = project_root_for(&target_dir, workspace_root);
    if !target_dir.starts_with(&root) && target_dir != root {
        return Err(anyhow!(
            "target {} is outside project root {}",
            target_dir.display(),
            root.display()
        ));
    }
    let mut chain = Vec::new();
    let mut cur = target_dir.clone();
    loop {
        chain.push(cur.clone());
        if cur == root {
            break;
        }
        match cur.parent() {
            Some(parent) if parent != cur && parent.starts_with(&root) => {
                cur = parent.to_path_buf()
            }
            Some(parent) if parent == root => {
                chain.push(parent.to_path_buf());
                break;
            }
            _ => break,
        }
    }
    chain.reverse();
    let mut out = Vec::new();
    for dir in chain {
        let candidate = dir.join("AGENTS.md");
        if candidate.is_file() {
            out.push(canonical_or_normalized(&candidate));
        }
    }
    Ok(out)
}

/// CLI entrypoint for the `instructions` internal CLI.
pub fn run_instructions_cli(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("Usage: instructions <path> [<path>...]");
        println!("Prints applicable AGENTS.md files from project root to each target, deduplicated with source paths.");
        return 0;
    }
    let workspace = workspace_root_from_env();
    match run_instructions(args, &workspace) {
        Ok(out) => {
            print!("{out}");
            0
        }
        Err(e) => {
            eprintln!("instructions: {e:#}");
            if args.is_empty() {
                2
            } else {
                1
            }
        }
    }
}

/// Build output for one or more target paths.
pub fn run_instructions(targets: &[String], workspace_root: &Path) -> Result<String> {
    if targets.is_empty() {
        return Err(anyhow!("usage: instructions <path> [<path>...]"));
    }
    let mut seen = HashSet::new();
    let mut blocks: Vec<(PathBuf, String)> = Vec::new();
    for target in targets {
        let target_path = if Path::new(target).is_absolute() {
            PathBuf::from(target)
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("/"))
                .join(target)
        };
        let files = collect_for_path(&target_path, workspace_root)
            .map_err(|e| anyhow!("instructions: {e}"))?;
        for file in files {
            let key = file.clone();
            if seen.insert(key) {
                let content = fs::read_to_string(&file)
                    .map_err(|e| anyhow!("reading {}: {e}", file.display()))?;
                blocks.push((file, content));
            }
        }
    }
    let mut out = String::new();
    for (path, content) in blocks {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("# AGENTS.md ({})\n", path.display()));
        out.push_str(content.trim_end_matches('\n'));
        out.push('\n');
    }
    Ok(out)
}
