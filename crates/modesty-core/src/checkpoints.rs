use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Module 6: Git Tree Checkpoints (Zero-Disruption Temp Index)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointInfo {
    pub session_id: String,
    pub turn_id: String,
    pub ref_name: String,
    pub tree_hash: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointRestoreResult {
    pub ok: bool,
    pub session_id: String,
    pub turn_id: String,
    pub tree_hash: String,
    pub backup_ref: Option<String>,
    pub message: String,
}

struct TempPathGuard(PathBuf);
impl Drop for TempPathGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) const MAX_COMPLETED_RECORDS: usize = 64;

/// Git flags for checkpoint snapshot/restore. Checkpoints live in private refs
/// with a temp index, so they must round-trip file bytes exactly: without this,
/// Git for Windows' default `core.autocrlf=true` restores LF files as CRLF.
const CHECKPOINT_BYTE_EXACT: [&str; 2] = ["-c", "core.autocrlf=false"];

#[derive(Debug, Clone)]
pub struct CheckpointManager {
    repo_dir: PathBuf,
    recent_refs: Arc<std::sync::Mutex<HashMap<String, VecDeque<String>>>>,
}

impl CheckpointManager {
    pub fn new(repo_dir: PathBuf) -> Self {
        Self {
            repo_dir,
            recent_refs: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    pub fn repo_dir(&self) -> &Path {
        &self.repo_dir
    }

    fn prune_excess_checkpoints(&self, root: &Path, sess_sanitized: &str, new_ref: &str) {
        let mut to_delete: Vec<String> = Vec::new();
        {
            let mut guard = self.recent_refs.lock().unwrap_or_else(|e| e.into_inner());
            let q = guard.entry(sess_sanitized.to_string()).or_default();
            q.retain(|r| r != new_ref);
            q.push_back(new_ref.to_string());
            while q.len() > MAX_COMPLETED_RECORDS {
                if let Some(old) = q.pop_front() {
                    to_delete.push(old);
                }
            }
        }
        // Also enforce cap against any pre-existing refs on disk for this session
        let prefix = format!("refs/modesty/checkpoints/{sess_sanitized}/");
        if let Ok(out) = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "for-each-ref",
                "--sort=creatordate",
                "--format=%(refname)",
                &prefix,
            ])
            .output()
        {
            if out.status.success() {
                let refs: Vec<String> = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !to_delete.iter().any(|d| d == s))
                    .map(|s| s.to_string())
                    .collect();
                if refs.len() > MAX_COMPLETED_RECORDS {
                    let excess = refs.len() - MAX_COMPLETED_RECORDS;
                    // Already sorted oldest-first by git creatordate across all ref prefixes.
                    for old in refs.into_iter().take(excess) {
                        if old != new_ref {
                            to_delete.push(old);
                        }
                    }
                }
            }
        }
        for old_ref in to_delete {
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["update-ref", "-d", &old_ref])
                .output();
        }
    }

    pub fn sanitize_ref_component(raw: &str) -> String {
        let s: String = raw
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed = s.trim_matches('_');
        if trimmed.is_empty() {
            "default".to_string()
        } else {
            trimmed.chars().take(64).collect()
        }
    }

    pub fn git_root(&self) -> Option<PathBuf> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.repo_dir)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }

    /// Snapshot current working tree (tracked + untracked) into a git tree object via a temporary
    /// `GIT_INDEX_FILE` without touching the user's real `.git/index`, and store ref under
    /// `refs/modesty/checkpoints/<session_sanitized>/<turn_id>`.
    pub fn create_checkpoint(
        &self,
        session_id: &str,
        turn_id: &str,
        label: &str,
    ) -> Result<Option<CheckpointInfo>> {
        let Some(root) = self.git_root() else {
            return Ok(None);
        };
        let sess = Self::sanitize_ref_component(session_id);
        let turn = Self::sanitize_ref_component(turn_id);
        let ref_name = format!("refs/modesty/checkpoints/{sess}/{turn}");

        let tmp_index =
            std::env::temp_dir().join(format!("modesty-git-idx-{}.tmp", Uuid::new_v4()));
        let _guard = TempPathGuard(tmp_index.clone());

        // Seed temp index from HEAD if repo already has a commit
        let has_head = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "--verify", "HEAD"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if has_head {
            let rt = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .env("GIT_INDEX_FILE", &tmp_index)
                .args(["read-tree", "HEAD"])
                .output()
                .context("git read-tree HEAD failed")?;
            if !rt.status.success() {
                anyhow::bail!(
                    "git read-tree HEAD failed: {}",
                    String::from_utf8_lossy(&rt.stderr).trim()
                );
            }
        }

        let add = std::process::Command::new("git")
            .args(CHECKPOINT_BYTE_EXACT)
            .arg("-C")
            .arg(&root)
            .env("GIT_INDEX_FILE", &tmp_index)
            .args(["add", "-A"])
            .output()
            .context("git add -A failed")?;
        if !add.status.success() {
            anyhow::bail!(
                "git add -A failed: {}",
                String::from_utf8_lossy(&add.stderr).trim()
            );
        }

        let wt = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .env("GIT_INDEX_FILE", &tmp_index)
            .args(["write-tree"])
            .output()
            .context("git write-tree failed")?;
        if !wt.status.success() {
            anyhow::bail!(
                "git write-tree failed: {}",
                String::from_utf8_lossy(&wt.stderr).trim()
            );
        }
        let tree_hash = String::from_utf8_lossy(&wt.stdout).trim().to_string();
        if tree_hash.is_empty() {
            anyhow::bail!("git write-tree returned empty hash");
        }

        let upd = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["update-ref", &ref_name, &tree_hash])
            .output()
            .context("git update-ref failed")?;
        if !upd.status.success() {
            anyhow::bail!(
                "git update-ref failed: {}",
                String::from_utf8_lossy(&upd.stderr).trim()
            );
        }

        self.prune_excess_checkpoints(&root, &sess, &ref_name);

        Ok(Some(CheckpointInfo {
            session_id: session_id.to_string(),
            turn_id: turn,
            ref_name,
            tree_hash,
            label: label.to_string(),
        }))
    }

    pub fn list_checkpoints(&self, session_id: &str) -> Result<Vec<CheckpointInfo>> {
        let Some(root) = self.git_root() else {
            return Ok(Vec::new());
        };
        let sess = Self::sanitize_ref_component(session_id);
        let prefix = format!("refs/modesty/checkpoints/{sess}/");
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["for-each-ref", "--format=%(refname) %(objectname)", &prefix])
            .output()
            .context("git for-each-ref failed")?;
        if !out.status.success() {
            return Ok(Vec::new());
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut items = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.split_whitespace();
            let Some(ref_name) = parts.next() else {
                continue;
            };
            let Some(tree_hash) = parts.next() else {
                continue;
            };
            let turn_id = ref_name
                .strip_prefix(&prefix)
                .unwrap_or(ref_name)
                .to_string();
            items.push(CheckpointInfo {
                session_id: session_id.to_string(),
                turn_id: turn_id.clone(),
                ref_name: ref_name.to_string(),
                tree_hash: tree_hash.to_string(),
                label: format!("Checkpoint {turn_id}"),
            });
        }
        items.reverse();
        Ok(items)
    }

    /// Enumerate session ids that have at least one checkpoint ref, most recent first.
    /// A ref is `refs/modesty/checkpoints/<session>/<turn_id>`; the session
    /// component is the first path segment after the prefix.
    ///
    /// Recency is derived from the per-session MAXIMUM turn id: turn ids are
    /// timestamp-prefixed (`%Y%m%d%H%M%S`-uuid6), so the largest turn id is a
    /// chronological heuristic for the most recently checkpointed session.
    /// Note that git's `creatordate` is EMPTY for the tree-pointing refs this
    /// manager writes, so `--sort=creatordate` degenerates to a no-op and
    /// refname-order enumeration cannot be trusted for recency. Callers with
    /// sessions.db access should prefer its `updated_at` ordering (see the
    /// CLI bare-checkpoint path).
    pub fn list_sessions(&self) -> Result<Vec<String>> {
        let Some(root) = self.git_root() else {
            return Ok(Vec::new());
        };
        let prefix = "refs/modesty/checkpoints/";
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["for-each-ref", "--format=%(refname)", prefix])
            .output()
            .context("git for-each-ref failed")?;
        if !out.status.success() {
            return Ok(Vec::new());
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut max_turn: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some(rest) = trimmed.strip_prefix(prefix) else {
                continue;
            };
            let mut parts = rest.split('/');
            let Some(session) = parts.next() else {
                continue;
            };
            if session.is_empty() {
                continue;
            }
            let Some(turn_id) = parts.next() else {
                continue;
            };
            if turn_id.is_empty() {
                continue;
            }
            let entry = max_turn
                .entry(session.to_string())
                .or_insert_with(|| turn_id.to_string());
            if turn_id > entry.as_str() {
                *entry = turn_id.to_string();
            }
        }
        let mut sessions: Vec<(String, String)> = max_turn.into_iter().collect();
        sessions.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(sessions.into_iter().map(|(s, _)| s).collect())
    }

    /// Restore the working tree to a previously saved checkpoint tree hash.
    /// Always saves a safety backup ref of the current working tree first, and restores
    /// using a temporary `GIT_INDEX_FILE` so the user's real `.git/index` stays intact.
    pub fn restore_checkpoint(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<CheckpointRestoreResult> {
        let root = self
            .git_root()
            .ok_or_else(|| anyhow::anyhow!("workspace is not a git repository"))?;
        let sess = Self::sanitize_ref_component(session_id);
        let turn = Self::sanitize_ref_component(turn_id);
        let ref_name = format!("refs/modesty/checkpoints/{sess}/{turn}");

        let rev = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["rev-parse", "--verify", &ref_name])
            .output()
            .context("git rev-parse checkpoint failed")?;
        if !rev.status.success() {
            anyhow::bail!("checkpoint not found: {ref_name}");
        }
        let target_tree = String::from_utf8_lossy(&rev.stdout).trim().to_string();

        // Save safety backup of current working tree before restoring
        let backup_turn = format!(
            "pre-restore-{}-{}",
            Utc::now().format("%Y%m%d%H%M%S"),
            &Uuid::new_v4().to_string()[..6]
        );
        let backup_cp = self.create_checkpoint(session_id, &backup_turn, "safety backup")?;
        let backup_ref = backup_cp.as_ref().map(|c| c.ref_name.clone());
        let backup_tree = backup_cp.as_ref().map(|c| c.tree_hash.clone());

        // Restore working tree via temp GIT_INDEX_FILE:
        // Load backup_tree (current worktree state) into temp index, then `read-tree --reset -u target_tree`
        // so modified/deleted files are restored AND files created after checkpoint are cleanly removed.
        let tmp_index =
            std::env::temp_dir().join(format!("modesty-git-restore-{}.tmp", Uuid::new_v4()));
        let _guard = TempPathGuard(tmp_index.clone());
        if let Some(ref bt) = backup_tree {
            let seed = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .env("GIT_INDEX_FILE", &tmp_index)
                .args(["read-tree", bt])
                .output()
                .context("git read-tree backup failed")?;
            if !seed.status.success() {
                anyhow::bail!(
                    "git read-tree backup failed: {}",
                    String::from_utf8_lossy(&seed.stderr).trim()
                );
            }
        }
        let apply = std::process::Command::new("git")
            .args(CHECKPOINT_BYTE_EXACT)
            .arg("-C")
            .arg(&root)
            .env("GIT_INDEX_FILE", &tmp_index)
            .args(["read-tree", "--reset", "-u", &target_tree])
            .output()
            .context("git read-tree --reset -u failed")?;
        if !apply.status.success() {
            anyhow::bail!(
                "git restore checkpoint failed: {}",
                String::from_utf8_lossy(&apply.stderr).trim()
            );
        }

        let short_end = target_tree.floor_char_boundary(target_tree.len().min(10));
        let short_tree = &target_tree[..short_end];
        let message = format!(
            "Restored checkpoint '{turn}' (tree {short_tree}){}",
            backup_ref
                .as_deref()
                .map(|r| format!("; safety backup saved at {r}"))
                .unwrap_or_default()
        );
        Ok(CheckpointRestoreResult {
            ok: true,
            session_id: session_id.to_string(),
            turn_id: turn,
            tree_hash: target_tree,
            backup_ref,
            message,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn init_temp_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let out = Command::new("git")
            .arg("init")
            .arg(&root)
            .output()
            .expect("git init");
        assert!(out.status.success(), "git init failed: {:?}", out);
        for (k, v) in [
            ("user.email", "test@example.com"),
            ("user.name", "Test"),
            ("commit.gpgsign", "false"),
        ] {
            let out = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["config", k, v])
                .output()
                .expect("git config");
            assert!(out.status.success());
        }
        (dir, root)
    }

    #[test]
    fn list_sessions_returns_most_recent_first() {
        let (_dir, root) = init_temp_repo();
        let mgr = CheckpointManager::new(root.clone());

        // create the alphabetically-LAST session FIRST, then the
        // alphabetically-FIRST session LAST, with timestamp-prefixed turn ids.
        mgr.create_checkpoint("zeta", "20261216000000-z1", "dummy")
            .expect("zeta turn");
        mgr.create_checkpoint("alpha", "20261216000001-a1", "dummy")
            .expect("alpha turn-a1");
        mgr.create_checkpoint("alpha", "20261216000002-a2", "dummy")
            .expect("alpha turn-a2");

        let sessions = mgr.list_sessions().expect("list_sessions");
        assert_eq!(
            sessions,
            vec!["alpha".to_string(), "zeta".to_string()],
            "most recently checkpointed session should come first, got {sessions:?}"
        );

        // within-session ordering: newest turn id first
        let checkpoints = mgr.list_checkpoints("alpha").expect("list_checkpoints");
        let turn_ids: Vec<&str> = checkpoints.iter().map(|c| c.turn_id.as_str()).collect();
        assert_eq!(
            turn_ids,
            vec!["20261216000002-a2", "20261216000001-a1"],
            "checkpoints should be newest-first, got {turn_ids:?}"
        );
    }

    #[test]
    fn list_sessions_empty_repo_returns_empty() {
        let (_dir, root) = init_temp_repo();
        let mgr = CheckpointManager::new(root);
        let sessions = mgr.list_sessions().expect("list_sessions");
        assert!(sessions.is_empty());
    }
}
