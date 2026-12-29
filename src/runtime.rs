//! Shared temporary directory reference counting and child-agent slots.
//!
//! A shared tmpdir (`ONESH_TMPDIR`) is shared by all processes descending from
//! one parent session. It is created mode 0700 by the owner, joined by children
//! (each holds an flock on its own reference file), and removed by the last
//! process to exit. Crashed processes leave unlocked reference files that are
//! cleaned up by the next exit.

use anyhow::{anyhow, Context, Result};
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::util::{ensure_dir_mode, random_hex, FileLock};

pub struct SharedTmp {
    dir: PathBuf,
    ref_path: Option<PathBuf>,
    _ref_lock: Option<File>,
    owned_create: bool,
}

impl SharedTmp {
    /// Create a new private shared tmpdir under `base` (0700).
    pub fn create(base: &Path) -> Result<Self> {
        ensure_dir_mode(base, 0o700)?;
        let dir = base.join(format!("onesh-{}", random_hex(8)));
        ensure_dir_mode(&dir, 0o700)?;
        let mut st = Self::join(&dir)?;
        st.owned_create = true;
        Ok(st)
    }

    /// Join an existing shared tmpdir (validating ownership/permissions).
    pub fn join(dir: &Path) -> Result<Self> {
        ensure_dir_mode(dir, 0o700)?;
        let md = fs::metadata(dir).with_context(|| format!("stat {}", dir.display()))?;
        let euid = unsafe { libc::geteuid() };
        if md.uid() != euid {
            return Err(anyhow!(
                "refusing shared tmpdir {} owned by uid {} (current uid {})",
                dir.display(),
                md.uid(),
                euid
            ));
        }
        if md.mode() & 0o077 != 0 {
            return Err(anyhow!(
                "refusing shared tmpdir {} with group/other permissions {:o}",
                dir.display(),
                md.mode() & 0o777
            ));
        }
        let meta_lock_path = dir.join(".meta.lock");
        let meta = FileLock::exclusive(&meta_lock_path)?;
        let refs_dir = dir.join(".refs");
        ensure_dir_mode(&refs_dir, 0o700)?;
        let ref_path = refs_dir.join(format!("{}-{}", std::process::id(), random_hex(4)));
        let mut ref_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&ref_path)?;
        use std::io::Write;
        writeln!(ref_file, "pid={}", std::process::id()).ok();
        let rc = unsafe {
            libc::flock(
                std::os::fd::AsRawFd::as_raw_fd(&ref_file),
                libc::LOCK_EX | libc::LOCK_NB,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error()).context("locking shared tmp ref");
        }
        drop(meta);
        Ok(Self {
            dir: dir.to_path_buf(),
            ref_path: Some(ref_path),
            _ref_lock: Some(ref_file),
            owned_create: false,
        })
    }

    /// Attach to `ONESH_TMPDIR` if present, otherwise create a fresh one under
    /// `base`. Returns (handle, created_owner).
    pub fn attach_or_create(env_value: Option<&std::ffi::OsStr>, base: &Path) -> Result<Self> {
        if let Some(v) = env_value {
            let dir = PathBuf::from(v);
            if dir.exists() {
                return Self::join(&dir);
            }
            // Parent died and removed it before we started; create fresh dir.
            ensure_dir_mode(&dir, 0o700)?;
            let mut st = Self::join(&dir)?;
            st.owned_create = true;
            return Ok(st);
        }
        Self::create(base)
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    pub fn was_created(&self) -> bool {
        self.owned_create
    }

    fn remove_self(&mut self) {
        let Some(ref_path) = self.ref_path.take() else {
            return;
        };
        let dir = self.dir.clone();
        let meta_lock_path = dir.join(".meta.lock");
        let meta = FileLock::exclusive(&meta_lock_path).ok();
        // Remove our reference first; our flock stays live until _ref_lock drops,
        // which is fine because we no longer need to be counted.
        let _ = fs::remove_file(&ref_path);
        // Drop our flock only after deciding/cleaning.
        let refs_dir = dir.join(".refs");
        let mut active = 0usize;
        if let Ok(entries) = fs::read_dir(&refs_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p == ref_path {
                    continue;
                }
                match FileLock::try_exclusive(&p) {
                    Ok(Some(_lock)) => {
                        // Unlocked stale reference from a crashed process.
                        let _ = fs::remove_file(&p);
                    }
                    Ok(None) => {
                        active += 1;
                    }
                    Err(_) => {
                        // Cannot open (e.g. removed concurrently); ignore.
                    }
                }
            }
        }
        self._ref_lock.take();
        drop(meta);
        if active == 0 {
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

impl Drop for SharedTmp {
    fn drop(&mut self) {
        self.remove_self();
    }
}

#[derive(Debug)]
pub struct SlotGuard {
    _lock: FileLock,
    pub slot: usize,
}

/// Acquire one of `concurrency` shared child-agent slots under `tmpdir`.
/// With `wait=true`, waits until a slot frees; with `wait=false`, fails
/// immediately when all slots are occupied.
pub async fn acquire_slot(tmpdir: &Path, concurrency: usize, wait: bool) -> Result<SlotGuard> {
    if concurrency == 0 {
        return Err(anyhow!("agent concurrency must be >= 1"));
    }
    let slots_dir = tmpdir.join(".slots");
    ensure_dir_mode(&slots_dir, 0o700)?;
    loop {
        for i in 0..concurrency {
            let path = slots_dir.join(format!("slot-{i:03}"));
            if let Some(lock) = FileLock::try_exclusive(&path)? {
                return Ok(SlotGuard {
                    _lock: lock,
                    slot: i,
                });
            }
        }
        if !wait {
            return Err(anyhow!(
                "no free child agent slot (concurrency limit {concurrency}); immediate failure for recursive child"
            ));
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Count currently occupied child-agent slots (used by the TUI stats line).
pub fn count_active_slots(tmpdir: &Path, concurrency: usize) -> usize {
    let slots_dir = tmpdir.join(".slots");
    let mut active = 0;
    for i in 0..concurrency {
        let path = slots_dir.join(format!("slot-{i:03}"));
        if !path.exists() {
            continue;
        }
        match FileLock::try_exclusive(&path) {
            Ok(Some(_)) => {
                // We acquired it, so it was free.
            }
            Ok(None) => active += 1,
            Err(_) => {}
        }
    }
    active
}

/// Mark a shared tmpdir path as owned by the current user and 0700.
pub fn validate_private_dir(dir: &Path) -> Result<()> {
    let md = fs::metadata(dir)?;
    let euid = unsafe { libc::geteuid() };
    if md.uid() != euid {
        return Err(anyhow!(
            "directory {} is not owned by current user",
            dir.display()
        ));
    }
    if md.permissions().mode() & 0o077 != 0 {
        return Err(anyhow!(
            "directory {} is group/world accessible",
            dir.display()
        ));
    }
    Ok(())
}

#[allow(dead_code)]
fn _arc(_: Arc<()>) {}
