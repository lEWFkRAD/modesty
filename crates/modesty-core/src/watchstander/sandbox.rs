use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32};
use std::time::Duration as StdDuration;

use anyhow::{bail, Context, Result};
use modesty_effects::{EffectDecision, EffectRequest};
use modesty_llm::ToolCall;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::runtime::milestone::{run_verify_cmd_with_drain, VerifyCmdOutcome};

use super::{WatchContext, WATCH_TOOL_OUTPUT_CAP};

// ---------------------------------------------------------------------------
// RAII Isolated Git Worktree Guard (Tier-1 Proof Staging — Zero Live Mutation)
// ---------------------------------------------------------------------------

pub struct IsolatedWorktreeGuard {
    repo_root: PathBuf,
    worktree_dir: PathBuf,
}

impl IsolatedWorktreeGuard {
    /// Create a detached isolated git worktree for `repo_dir` under `<data_dir>/watch-worktrees/<run_id>`.
    pub fn create(repo_dir: &Path, data_dir: &Path, run_id: &str) -> Result<Self> {
        let top = std::process::Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(repo_dir)
            .output()
            .with_context(|| format!("git rev-parse failed in {}", repo_dir.display()))?;
        if !top.status.success() {
            bail!("{} is not a git repository", repo_dir.display());
        }
        let repo_root = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim());
        let parent = data_dir.join("watch-worktrees");
        std::fs::create_dir_all(&parent)?;
        let safe_id: String = run_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let wt_dir = parent.join(format!("wt-{safe_id}-{}", &Uuid::new_v4().to_string()[..8]));
        let add = std::process::Command::new("git")
            .args(["worktree", "add", "--detach"])
            .arg(&wt_dir)
            .arg("HEAD")
            .current_dir(&repo_root)
            .output()
            .context("git worktree add failed to spawn")?;
        if !add.status.success() {
            let stderr = String::from_utf8_lossy(&add.stderr);
            bail!("git worktree add failed: {}", stderr.trim());
        }
        let canon_wt = std::fs::canonicalize(&wt_dir).unwrap_or(wt_dir);
        Ok(Self {
            repo_root,
            worktree_dir: canon_wt,
        })
    }

    pub fn path(&self) -> &Path {
        &self.worktree_dir
    }

    /// Extract a unified diff of all modifications and newly added files inside the isolated worktree.
    pub fn extract_diff(&self) -> Result<String> {
        // Mark any untracked files intent-to-add so `git diff HEAD` captures them cleanly.
        let _ = std::process::Command::new("git")
            .args(["add", "-N", "."])
            .current_dir(&self.worktree_dir)
            .output();
        let out = std::process::Command::new("git")
            .args(["diff", "HEAD"])
            .current_dir(&self.worktree_dir)
            .output()
            .context("git diff HEAD failed in isolated worktree")?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            bail!("git diff failed: {}", stderr.trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Run a verification command inside the isolated worktree with bounded output draining and timeout.
    pub fn run_verify(&self, verify_cmd: &str, timeout: StdDuration) -> Result<(bool, String)> {
        let cancel = AtomicBool::new(false);
        let pgid = AtomicI32::new(0);
        match run_verify_cmd_with_drain(&self.worktree_dir, verify_cmd, &cancel, &pgid, timeout)? {
            VerifyCmdOutcome::Exited {
                status,
                stdout,
                stderr,
            } => {
                let code = status.code().unwrap_or(-1);
                let out_s = String::from_utf8_lossy(&stdout);
                let err_s = String::from_utf8_lossy(&stderr);
                let combined: String = format!(
                    "exit_code={code}\nstdout:\n{}\nstderr:\n{}",
                    out_s.trim().chars().take(1800).collect::<String>(),
                    err_s.trim().chars().take(1800).collect::<String>()
                );
                Ok((status.success(), combined))
            }
            VerifyCmdOutcome::TimedOut => Ok((
                false,
                format!("verify_cmd timed out after {}s", timeout.as_secs()),
            )),
            VerifyCmdOutcome::Cancelled => Ok((false, "verify_cmd cancelled".to_string())),
        }
    }
}

impl Drop for IsolatedWorktreeGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("git")
            .args(["worktree", "remove", "--force"])
            .arg(&self.worktree_dir)
            .current_dir(&self.repo_root)
            .output();
        if self.worktree_dir.exists() {
            let _ = std::fs::remove_dir_all(&self.worktree_dir);
        }
        let _ = std::process::Command::new("git")
            .args(["worktree", "prune"])
            .current_dir(&self.repo_root)
            .output();
    }
}

/// Resolve `rel_or_abs` strictly inside `jail_root`, refusing traversal (`..`) or symlink escape.
pub(super) fn resolve_jailed_path(jail_root: &Path, raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("empty path");
    }
    let canon_root = std::fs::canonicalize(jail_root).unwrap_or_else(|_| jail_root.to_path_buf());
    let candidate = {
        let p = Path::new(trimmed);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            canon_root.join(p)
        }
    };
    let normalized = modesty_effects::normalize_lexical(&candidate);
    if !normalized.starts_with(&canon_root) {
        bail!(
            "path '{}' escapes watchstander jail '{}'",
            trimmed,
            canon_root.display()
        );
    }
    if normalized.exists() {
        let canon_target = std::fs::canonicalize(&normalized)?;
        if !canon_target.starts_with(&canon_root) {
            bail!(
                "canonical path '{}' escapes watchstander jail '{}'",
                canon_target.display(),
                canon_root.display()
            );
        }
        Ok(canon_target)
    } else {
        // Verify nearest existing ancestor stays inside jail_root.
        let mut cur = normalized.parent();
        while let Some(anc) = cur {
            if anc.exists() {
                let canon_anc = std::fs::canonicalize(anc)?;
                if !canon_anc.starts_with(&canon_root) {
                    bail!(
                        "ancestor '{}' escapes watchstander jail '{}'",
                        canon_anc.display(),
                        canon_root.display()
                    );
                }
                break;
            }
            cur = anc.parent();
        }
        Ok(normalized)
    }
}

pub(super) fn watch_tool_specs(allow_worktree_writes: bool) -> Vec<Value> {
    let mut specs = vec![
        json!({
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a file inside the watchstander workspace (bounded line range).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "offset": {"type": "integer", "description": "1-based start line"},
                        "limit": {"type": "integer", "description": "Max lines (default 120)"}
                    },
                    "required": ["path"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "list_dir",
                "description": "List directory entries inside the watchstander workspace.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "Relative path (default '.')"}
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "search_files",
                "description": "Search workspace files for a case-insensitive substring (bounded).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "pattern": {"type": "string"},
                        "path": {"type": "string"}
                    },
                    "required": ["pattern"]
                }
            }
        }),
    ];
    if allow_worktree_writes {
        specs.push(json!({
            "type": "function",
            "function": {
                "name": "edit_file",
                "description": "Edit a file INSIDE the isolated Tier-1 git worktree (live repo stays untouched).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "old_str": {"type": "string"},
                        "new_str": {"type": "string"},
                        "replace_all": {"type": "boolean", "description": "Replace all occurrences of old_str (default false)"}
                    },
                    "required": ["path", "old_str", "new_str"]
                }
            }
        }));
        specs.push(json!({
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "Write a file INSIDE the isolated Tier-1 git worktree (live repo stays untouched).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "content": {"type": "string"}
                    },
                    "required": ["path", "content"]
                }
            }
        }));
    }
    specs
}

pub(super) fn execute_jailed_watch_tool(
    tc: &ToolCall,
    jail_root: &Path,
    ctx: &WatchContext,
    in_isolated_worktree: bool,
) -> (bool, String) {
    let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
    match tc.name.as_str() {
        "read_file" => {
            let raw = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let path = match resolve_jailed_path(jail_root, raw) {
                Ok(p) => p,
                Err(e) => return (false, format!("DENIED: {e}")),
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                return (false, format!("Could not read '{}'", raw));
            };
            let offset = args
                .get("offset")
                .and_then(|v| v.as_u64())
                .unwrap_or(1)
                .saturating_sub(1) as usize;
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(120)
                .clamp(1, 300) as usize;
            let mut out = String::new();
            for (idx, line) in text.lines().enumerate().skip(offset).take(limit) {
                out.push_str(&format!("{}: {}\n", idx + 1, line));
                if out.len() >= WATCH_TOOL_OUTPUT_CAP {
                    out.push_str("\n[truncated]");
                    break;
                }
            }
            (true, out)
        }
        "list_dir" => {
            let raw = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let path = match resolve_jailed_path(jail_root, raw) {
                Ok(p) => p,
                Err(e) => return (false, format!("DENIED: {e}")),
            };
            let Ok(entries) = std::fs::read_dir(&path) else {
                return (false, format!("Could not list '{}'", raw));
            };
            let mut names: Vec<String> = entries
                .flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    if n == ".git" || n == "target" || n == "node_modules" {
                        return None;
                    }
                    let suffix = if e.path().is_dir() { "/" } else { "" };
                    Some(format!("{n}{suffix}"))
                })
                .collect();
            names.sort();
            names.truncate(120);
            (true, names.join("\n"))
        }
        "search_files" => {
            let pat = args
                .get("pattern")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if pat.is_empty() {
                return (
                    false,
                    "search_files requires a non-empty pattern".to_string(),
                );
            }
            let raw = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let root = match resolve_jailed_path(jail_root, raw) {
                Ok(p) => p,
                Err(e) => return (false, format!("DENIED: {e}")),
            };
            let mut hits = Vec::new();
            let mut stack = vec![root.clone()];
            let mut scanned = 0usize;
            while let Some(dir) = stack.pop() {
                if hits.len() >= 40 || scanned >= 400 {
                    break;
                }
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let p = entry.path();
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name == ".git" || name == "target" || name == "node_modules" {
                        continue;
                    }
                    if p.is_dir() {
                        stack.push(p);
                        continue;
                    }
                    scanned += 1;
                    let Ok(meta) = p.metadata() else { continue };
                    if meta.len() > 256 * 1024 {
                        continue;
                    }
                    let Ok(text) = std::fs::read_to_string(&p) else {
                        continue;
                    };
                    for (idx, line) in text.lines().enumerate() {
                        if line.to_ascii_lowercase().contains(&pat) {
                            let rel = p
                                .strip_prefix(&root)
                                .unwrap_or(&p)
                                .to_string_lossy()
                                .replace('\\', "/");
                            hits.push(format!(
                                "{}:{}: {}",
                                rel,
                                idx + 1,
                                line.trim().chars().take(120).collect::<String>()
                            ));
                            if hits.len() >= 40 {
                                break;
                            }
                        }
                    }
                }
            }
            if hits.is_empty() {
                (true, format!("No matches for '{pat}'"))
            } else {
                (true, hits.join("\n"))
            }
        }
        "edit_file" => {
            let raw = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let old_str = crate::runtime::text_arg(&args, "old_str");
            let old_str = old_str.as_str();
            let new_str = crate::runtime::text_arg(&args, "new_str");
            let new_str = new_str.as_str();
            let replace_all = args
                .get("replace_all")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let eff = EffectRequest::EditFile {
                path: raw.to_string(),
                old_str: old_str.to_string(),
                new_str: new_str.to_string(),
                replace_all,
            };
            if ctx.evaluate_effect(&eff, None, in_isolated_worktree) != EffectDecision::Auto {
                return (
                    false,
                    "DENIED: edit_file is blocked outside isolated Tier-1 worktrees or on protected files."
                        .to_string(),
                );
            }
            let path = match resolve_jailed_path(jail_root, raw) {
                Ok(p) => p,
                Err(e) => return (false, format!("DENIED: {e}")),
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                return (false, format!("Could not read '{raw}' for edit"));
            };
            if old_str.is_empty() || !text.contains(old_str) {
                return (false, format!("old_str not found in '{raw}'"));
            }
            let replaced = if replace_all {
                text.replace(old_str, new_str)
            } else {
                text.replacen(old_str, new_str, 1)
            };
            match std::fs::write(&path, replaced) {
                Ok(()) => (true, format!("Edited '{raw}' inside isolated worktree.")),
                Err(e) => (false, format!("Failed writing '{raw}': {e}")),
            }
        }
        "write_file" => {
            let raw = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let content = crate::runtime::text_arg(&args, "content");
            let content = content.as_str();
            let eff = EffectRequest::WriteFile {
                path: raw.to_string(),
                content: content.to_string(),
            };
            if ctx.evaluate_effect(&eff, None, in_isolated_worktree) != EffectDecision::Auto {
                return (
                    false,
                    "DENIED: write_file is blocked outside isolated Tier-1 worktrees or on protected files."
                        .to_string(),
                );
            }
            let path = match resolve_jailed_path(jail_root, raw) {
                Ok(p) => p,
                Err(e) => return (false, format!("DENIED: {e}")),
            };
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match std::fs::write(&path, content) {
                Ok(()) => (
                    true,
                    format!(
                        "Wrote {} bytes to '{raw}' inside isolated worktree.",
                        content.len()
                    ),
                ),
                Err(e) => (false, format!("Failed writing '{raw}': {e}")),
            }
        }
        other => (
            false,
            format!("DENIED: tool '{other}' is not permitted in Watchstander mode."),
        ),
    }
}
