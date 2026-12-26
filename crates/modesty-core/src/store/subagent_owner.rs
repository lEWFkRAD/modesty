//! Tells which subagent rows belong to a process that is still alive.
//!
//! Several processes share one data directory (gateway, TUI, `modesty ask`). Each one that runs
//! subagents holds an operating system lock on its own file in `<data_dir>/subagent-owners/` and
//! writes that file's id into its rows. The system releases the lock when the process ends in any
//! way, so a crash or a reused process id can never look like a live owner.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use uuid::Uuid;

/// A sweep in another process can take a new file away before it is locked, so claiming retries.
const CLAIM_ATTEMPTS: usize = 5;

pub(crate) struct SubagentOwners {
    /// `None` for in-memory stores, which no other process can share.
    dir: Option<PathBuf>,
    claimed: OnceLock<OwnerLock>,
    warned: AtomicBool,
}

/// The lock of this process, held until the store is dropped or the process ends.
struct OwnerLock {
    id: String,
    path: PathBuf,
    _locked: File,
}

impl Drop for OwnerLock {
    fn drop(&mut self) {
        // A file that stays behind is unlocked, and the next start removes it.
        let _ = std::fs::remove_file(&self.path);
    }
}

impl SubagentOwners {
    pub(crate) fn new(data_dir: Option<&Path>) -> Self {
        Self {
            dir: data_dir.map(|d| d.join("subagent-owners")),
            claimed: OnceLock::new(),
            warned: AtomicBool::new(false),
        }
    }

    /// The owner id of this process. The lock is taken on first use and is always held before the
    /// id is written to a row. `None` when the file cannot be locked right now. The next call tries
    /// again, so a short disk error does not leave this process without an owner id for good.
    pub(crate) fn claim(&self) -> Option<&str> {
        if self.claimed.get().is_none() {
            match lock_new_owner_file(self.dir.as_deref()?) {
                // If another thread was faster, its lock stays and this one is dropped.
                Ok(lock) => drop(self.claimed.set(lock)),
                Err(e) if !self.warned.swap(true, Ordering::Relaxed) => {
                    tracing::warn!("subagents run without an owner lock for now: {e}");
                }
                Err(e) => tracing::debug!("still no subagent owner lock: {e}"),
            }
        }
        self.claimed.get().map(|lock| lock.id.as_str())
    }

    /// True only when the owner has certainly ended. Rows without a usable owner id come from an
    /// older build or an in-memory store and count as ended, as they always did.
    pub(crate) fn has_ended(&self, owner_id: Option<&str>) -> bool {
        let (Some(dir), Some(id)) = (
            self.dir.as_deref(),
            owner_id.and_then(|id| Uuid::parse_str(id).ok()),
        ) else {
            return true;
        };
        match lock_if_ended(&owner_path(dir, &id.to_string())) {
            Ok(ended) => ended.is_some(),
            Err(e) if e.kind() == ErrorKind::NotFound => true,
            Err(e) => {
                tracing::warn!("cannot check subagent owner {id}: {e}");
                false
            }
        }
    }

    /// Remove the files that ended processes left behind.
    pub(crate) fn sweep(&self) -> io::Result<()> {
        let Some(dir) = self.dir.as_deref() else {
            return Ok(());
        };
        let entries = match std::fs::read_dir(dir) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        for entry in entries {
            let path = entry?.path();
            let removed = match lock_if_ended(&path) {
                Ok(Some(_locked)) => std::fs::remove_file(&path),
                Ok(None) => Ok(()),
                Err(e) => Err(e),
            };
            match removed {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

fn owner_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.lock"))
}

fn lock_new_owner_file(dir: &Path) -> io::Result<OwnerLock> {
    std::fs::create_dir_all(dir)?;
    for _ in 0..CLAIM_ATTEMPTS {
        let id = Uuid::new_v4().to_string();
        let path = owner_path(dir, &id);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        match file.try_lock() {
            // A sweep removes a file only while it holds the lock itself, so a file that still
            // exists now stays until this process ends.
            Ok(()) if path.exists() => {
                return Ok(OwnerLock {
                    id,
                    path,
                    _locked: file,
                })
            }
            Ok(()) | Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => {
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
        }
    }
    Err(io::Error::other(
        "owner file was removed before it was locked",
    ))
}

/// The locked file when its owner has ended, or `None` while the owner is alive. The lock is
/// shared so that two processes that check at the same moment do not take each other for the owner.
fn lock_if_ended(path: &Path) -> io::Result<Option<File>> {
    let file = File::open(path)?;
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_claim_is_tried_again() {
        let tmp = tempfile::tempdir().unwrap();
        // A file in the place of the directory makes the first claims fail.
        let blocker = tmp.path().join("subagent-owners");
        std::fs::write(&blocker, b"").unwrap();
        let owners = SubagentOwners::new(Some(tmp.path()));
        assert_eq!(owners.claim(), None);
        assert_eq!(owners.claim(), None);

        std::fs::remove_file(&blocker).unwrap();
        let id = owners
            .claim()
            .expect("the claim is tried again")
            .to_string();
        assert_eq!(owners.claim(), Some(id.as_str()));
        let other = SubagentOwners::new(Some(tmp.path()));
        assert!(!other.has_ended(Some(&id)));
        drop(owners);
        assert!(other.has_ended(Some(&id)));
    }
}
