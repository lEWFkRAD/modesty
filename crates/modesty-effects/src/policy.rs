//! Effect request types, risk tiers, policy evaluation, and approval/outcome models.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

use crate::command_rules::{find_ask_first, find_blocked, folders_to_ask_about, BlockedCommand};
use crate::delete_card::DeleteCard;
use crate::folder_deletes::FolderDelete;

// ---------------------------------------------------------------------------
// Decision / risk types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EffectDecision {
    Auto,
    Confirm,
    Deny,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    Low,
    Medium,
    High,
}

// ---------------------------------------------------------------------------
// Effect requests
// ---------------------------------------------------------------------------

/// Maximum shell command timeout (seconds) selectable by the model via `terminal(timeout_secs=...)`.
pub const MAX_EXEC_TIMEOUT_SECS: u64 = 1800;
/// Default shell command timeout (seconds) when `timeout_secs` is omitted.
pub const DEFAULT_EXEC_TIMEOUT_SECS: u64 = 120;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EffectRequest {
    ApplyVerifiedDiff {
        repo_dir: String,
        diff: String,
        verified_badge: bool,
    },
    WriteFile {
        path: String,
        content: String,
    },
    EditFile {
        path: String,
        old_str: String,
        new_str: String,
        #[serde(default)]
        replace_all: bool,
    },
    ExecCommand {
        command: String,
        cwd: Option<String>,
        timeout_secs: Option<u64>,
    },
    PluginTool {
        plugin: String,
        tool: String,
        args: serde_json::Value,
        #[serde(default)]
        read_only: bool,
    },
    SendMessage {
        gateway: String,
        target: String,
        text: String,
    },
    /// Put a checked change of Modesty's own harness or engine live, or take the last one back.
    SelfRebuild {
        /// The change, or for a rollback `harness` or `engine`.
        change: String,
        rollback: bool,
        /// What `modesty-evolve` says about it: the text that the owner decides on.
        #[serde(default)]
        card: String,
    },
    FileAttach {
        path: String,
        label: Option<String>,
    },
    WebSearch {
        query: String,
        count: u32,
    },
    WebSearchEx {
        query: String,
        count: u32,
        #[serde(default)]
        domain: Option<String>,
        #[serde(default)]
        recency: Option<String>,
    },
    WebFetch {
        url: String,
    },
}

impl EffectRequest {
    pub fn kind_name(&self) -> &'static str {
        match self {
            EffectRequest::ApplyVerifiedDiff { .. } => "apply_verified_diff",
            EffectRequest::WriteFile { .. } => "write_file",
            EffectRequest::EditFile { .. } => "edit_file",
            EffectRequest::ExecCommand { .. } => "exec_command",
            EffectRequest::PluginTool { .. } => "plugin_tool",
            EffectRequest::SendMessage { .. } => "send_message",
            EffectRequest::SelfRebuild { .. } => "self_rebuild",
            EffectRequest::FileAttach { .. } => "file_attach",
            EffectRequest::WebSearch { .. } | EffectRequest::WebSearchEx { .. } => "web_search",
            EffectRequest::WebFetch { .. } => "web_fetch",
        }
    }

    pub fn risk_tier(&self) -> RiskTier {
        match self {
            EffectRequest::ApplyVerifiedDiff { .. } => RiskTier::Medium,
            EffectRequest::WriteFile { .. } => RiskTier::Medium,
            EffectRequest::EditFile { .. } => RiskTier::Medium,
            EffectRequest::ExecCommand { .. } => RiskTier::Medium,
            EffectRequest::PluginTool {
                read_only: true, ..
            } => RiskTier::Low,
            EffectRequest::PluginTool {
                read_only: false, ..
            } => RiskTier::Medium,
            EffectRequest::SendMessage { .. } => RiskTier::High,
            EffectRequest::SelfRebuild { .. } => RiskTier::High,
            EffectRequest::FileAttach { .. } => RiskTier::Low,
            EffectRequest::WebSearch { .. } | EffectRequest::WebSearchEx { .. } => RiskTier::Low,
            EffectRequest::WebFetch { .. } => RiskTier::Low,
        }
    }

    pub fn summary(&self) -> String {
        match self {
            EffectRequest::ApplyVerifiedDiff {
                repo_dir,
                verified_badge,
                ..
            } => {
                format!(
                    "Apply verified diff in {} (badge={})",
                    repo_dir, verified_badge
                )
            }
            EffectRequest::WriteFile { path, .. } => format!("Write file {}", path),
            EffectRequest::EditFile { path, .. } => format!("Edit file {}", path),
            EffectRequest::ExecCommand { command, .. } => format!("Exec: {}", command),
            EffectRequest::PluginTool {
                plugin, tool, args, ..
            } => {
                let mut s = format!("Plugin {}.{}", plugin, tool);
                // The tailscale_site tool can expose a site to the public
                // internet (Funnel) or run a supervised shell command on the
                // host. Both ride through this generic approval summary, so
                // call them out here, where the owner makes the decision.
                if plugin == "tailscale_site" {
                    if args
                        .get("exposure")
                        .and_then(|v| v.as_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("funnel"))
                    {
                        s.push_str(" -- WARNING: FUNNEL exposes this site to the PUBLIC INTERNET");
                    }
                    if let Some(cmd) = args
                        .get("command")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|c| !c.is_empty())
                    {
                        s.push_str(&format!(" -- WARNING: runs supervised command: {cmd}"));
                    }
                }
                s
            }
            EffectRequest::SendMessage {
                gateway, target, ..
            } => {
                format!("Send message via {} to {}", gateway, target)
            }
            EffectRequest::SelfRebuild {
                change,
                rollback,
                card,
            } => match (card.is_empty(), rollback) {
                (false, _) => card.clone(),
                (true, true) => format!("Take back the last {change} change"),
                (true, false) => format!("Put the change {change} live"),
            },
            EffectRequest::FileAttach { path, label } => match label {
                Some(l) => format!("Attach file {} ({})", path, l),
                None => format!("Attach file {}", path),
            },
            EffectRequest::WebSearch { query, .. } => format!("Web search: {}", query),
            EffectRequest::WebSearchEx {
                query,
                domain,
                recency,
                ..
            } => {
                let mut s = format!("Web search: {}", query);
                if let Some(d) = domain.as_deref().filter(|d| !d.trim().is_empty()) {
                    s.push_str(&format!(" [site:{}]", d.trim()));
                }
                if let Some(r) = recency.as_deref().filter(|r| !r.trim().is_empty()) {
                    s.push_str(&format!(" [recency:{}]", r.trim()));
                }
                s
            }
            EffectRequest::WebFetch { url } => format!("Fetch {}", url),
        }
    }
}

// ---------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------

fn default_plugin_tool_read() -> EffectDecision {
    EffectDecision::Auto
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectPolicy {
    pub auto_apply_verified_diff: bool,
    pub allowed_workspaces: Vec<String>,
    pub write_file: EffectDecision,
    pub exec_command: EffectDecision,
    pub plugin_tool: EffectDecision,
    #[serde(default = "default_plugin_tool_read")]
    pub plugin_tool_read: EffectDecision,
    pub send_message: EffectDecision,
    pub deny_command_patterns: Vec<String>,
    /// Commands that always ask first, matched like `deny_command_patterns`. Auto-approve
    /// never lifts this, and a pattern that is also denied stays denied.
    #[serde(default)]
    pub confirm_command_patterns: Vec<String>,
    /// Plugin tools that always ask first, written `mcp__<plugin>__<tool>`. Auto-approve
    /// and a read-only hint never lift this: it is for tools that act on the outside
    /// world on the operator's behalf, such as sending a text message.
    #[serde(default)]
    pub confirm_plugin_tools: Vec<String>,
}

impl Default for EffectPolicy {
    fn default() -> Self {
        Self {
            auto_apply_verified_diff: true,
            allowed_workspaces: vec![],
            write_file: EffectDecision::Confirm,
            exec_command: EffectDecision::Confirm,
            plugin_tool: EffectDecision::Confirm,
            plugin_tool_read: EffectDecision::Auto,
            send_message: EffectDecision::Confirm,
            deny_command_patterns: vec![
                "rm -rf /".to_string(),
                "mkfs".to_string(),
                "dd if=".to_string(),
                ":(){ :|:& };:".to_string(),
                "shutdown".to_string(),
                "reboot".to_string(),
            ],
            confirm_command_patterns: vec![],
            confirm_plugin_tools: vec![],
        }
    }
}

/// Fold a plugin tool name so `-`/`_` and letter case cannot be used to sidestep
/// `confirm_plugin_tools`.
fn fold_plugin_tool_name(name: &str) -> String {
    name.trim()
        .chars()
        .map(|c| match c {
            '-' => '_',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

/// Lexically normalize `.` and `..` path components without requiring the path to exist on disk.
pub fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {
                    // At root, ignore extra `..`.
                }
                _ => {
                    // Preserve leading `..` on relative paths.
                    out.push(comp.as_os_str());
                }
            },
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

fn canonicalize_best_effort_path(path: &Path) -> PathBuf {
    if let Ok(c) = fs::canonicalize(path) {
        return c;
    }
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path.to_path_buf();
    loop {
        if let Ok(c) = fs::canonicalize(&cur) {
            let mut resolved = c;
            for seg in missing.into_iter().rev() {
                resolved.push(seg);
            }
            return normalize_lexical(&resolved);
        }
        match cur.file_name() {
            Some(name) => {
                missing.push(name.to_os_string());
                if !cur.pop() {
                    return normalize_lexical(path);
                }
            }
            None => return normalize_lexical(path),
        }
    }
}

/// Returns `true` when `path` targets credential stores, Modesty's own security/config
/// files, shell startup files, or system `/etc` paths.
pub fn is_sensitive_target_path(raw: &str) -> bool {
    let expanded = crate::shell::expand_path(raw.trim());
    let resolved = canonicalize_best_effort_path(&expanded);
    if resolved.starts_with(Path::new("/etc")) {
        return true;
    }
    if let Some(home) = dirs::home_dir() {
        let home_canon = canonicalize_best_effort_path(&home);
        if let Ok(rel) = resolved.strip_prefix(&home_canon) {
            let mut comps = rel.components();
            if let Some(std::path::Component::Normal(first)) = comps.next() {
                let first_s = first.to_string_lossy();
                if matches!(
                    first_s.as_ref(),
                    ".ssh"
                        | ".gnupg"
                        | ".aws"
                        | ".kube"
                        | ".netrc"
                        | ".bashrc"
                        | ".bash_profile"
                        | ".zshrc"
                        | ".zprofile"
                        | ".profile"
                ) {
                    return true;
                }
                if first_s == ".modesty" {
                    if let Some(std::path::Component::Normal(second)) = comps.next() {
                        let sec_s = second.to_string_lossy();
                        if matches!(
                            sec_s.as_ref(),
                            "master.key"
                                | "vault.enc"
                                | "gateway_token"
                                | "keys"
                                | "config.toml"
                                | "config.firm.toml"
                                | "scopes.toml"
                                | "orders.firm.md"
                        ) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

/// Returns `true` when `path` targets raw private key or vault material that must
/// never be attached or exfiltrated via `FileAttach`.
pub fn is_hard_denied_secret_path(raw: &str) -> bool {
    let expanded = crate::shell::expand_path(raw.trim());
    let resolved = canonicalize_best_effort_path(&expanded);
    if let Some(home) = dirs::home_dir() {
        let home_canon = canonicalize_best_effort_path(&home);
        if let Ok(rel) = resolved.strip_prefix(&home_canon) {
            let mut comps = rel.components();
            if let Some(std::path::Component::Normal(first)) = comps.next() {
                let first_s = first.to_string_lossy();
                if matches!(
                    first_s.as_ref(),
                    ".ssh" | ".gnupg" | ".aws" | ".kube" | ".netrc"
                ) {
                    return true;
                }
                if first_s == ".modesty" {
                    if let Some(std::path::Component::Normal(second)) = comps.next() {
                        let sec_s = second.to_string_lossy();
                        if matches!(
                            sec_s.as_ref(),
                            "master.key" | "vault.enc" | "gateway_token" | "keys"
                        ) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

pub(crate) fn path_under_workspace(path: &str, workspaces: &[String]) -> bool {
    if workspaces.is_empty() {
        return true;
    }
    let p = canonicalize_best_effort_path(Path::new(path));
    workspaces.iter().any(|ws| {
        let w = canonicalize_best_effort_path(Path::new(ws));
        p.starts_with(&w) || p == w
    })
}

impl EffectPolicy {
    fn diff_is_in_allowed_workspace(&self, repo_dir: &str) -> bool {
        if self.allowed_workspaces.is_empty() {
            return true;
        }
        path_under_workspace(repo_dir, &self.allowed_workspaces)
    }

    /// Auto-approve is a shortcut for three of the settings above, not a layer on top of
    /// them, so what the settings say is always what happens. Outbound messages keep their
    /// own setting, and anything blocked stays blocked.
    pub fn set_auto_approve(&mut self, enabled: bool) {
        let (from, to) = if enabled {
            (EffectDecision::Confirm, EffectDecision::Auto)
        } else {
            (EffectDecision::Auto, EffectDecision::Confirm)
        };
        for decision in [
            &mut self.write_file,
            &mut self.exec_command,
            &mut self.plugin_tool,
        ] {
            if *decision == from {
                *decision = to;
            }
        }
    }

    /// True when `mcp__<plugin>__<tool>` is listed in `confirm_plugin_tools`.
    pub fn plugin_tool_always_confirms(&self, plugin: &str, tool: &str) -> bool {
        if self.confirm_plugin_tools.is_empty() {
            return false;
        }
        let called = fold_plugin_tool_name(&format!("mcp__{plugin}__{tool}"));
        self.confirm_plugin_tools
            .iter()
            .any(|listed| fold_plugin_tool_name(listed) == called)
    }

    /// The entry in `deny_command_patterns` that `command` matches, if any, whether as
    /// written or once its quoting, variables and encoding are undone. `cwd` is the folder it
    /// starts in, if known.
    pub fn blocked_command(&self, command: &str, cwd: Option<&str>) -> Option<BlockedCommand> {
        find_blocked(command, cwd, &self.deny_command_patterns)
    }

    /// The entry in `confirm_command_patterns` that `command` matches, if any. A rule about
    /// deleting folders lets scratch folders in `/tmp` go without a question.
    pub fn ask_first_command(&self, command: &str, cwd: Option<&str>) -> Option<BlockedCommand> {
        find_ask_first(command, cwd, &self.confirm_command_patterns)
    }

    /// The folders `command` deletes, when a rule in `confirm_command_patterns` is about that.
    pub(crate) fn ask_first_folders(&self, command: &str, cwd: Option<&str>) -> Vec<FolderDelete> {
        folders_to_ask_about(command, cwd, &self.confirm_command_patterns)
    }

    /// True for deleting a whole home folder, drive or system folder. That is never a
    /// question, also when deleting other folders is.
    pub(crate) fn wipes_too_much(&self, command: &str, cwd: Option<&str>) -> bool {
        self.ask_first_folders(command, cwd)
            .iter()
            .any(FolderDelete::is_a_wipe)
    }

    /// The rule that keeps `command` from running where nobody can approve it: in a job
    /// step, a hosted site or a standing order.
    pub fn blocked_unattended(&self, command: &str, cwd: Option<&str>) -> Option<BlockedCommand> {
        self.blocked_command(command, cwd)
            .or_else(|| self.ask_first_command(command, cwd))
    }

    /// On when none of those three would ask first.
    pub fn is_auto_approve(&self) -> bool {
        let covered = [self.write_file, self.exec_command, self.plugin_tool];
        covered.contains(&EffectDecision::Auto) && !covered.contains(&EffectDecision::Confirm)
    }

    pub fn evaluate(&self, req: &EffectRequest) -> EffectDecision {
        match req {
            EffectRequest::ApplyVerifiedDiff {
                repo_dir,
                verified_badge,
                ..
            } => {
                if !self.diff_is_in_allowed_workspace(repo_dir) {
                    EffectDecision::Confirm
                } else if self.auto_apply_verified_diff && *verified_badge {
                    EffectDecision::Auto
                } else {
                    // An untested diff is an ordinary file write.
                    self.write_file
                }
            }
            EffectRequest::WriteFile { path, .. } | EffectRequest::EditFile { path, .. } => {
                if is_sensitive_target_path(path) {
                    return EffectDecision::Confirm;
                }
                if !self.allowed_workspaces.is_empty()
                    && !path_under_workspace(path, &self.allowed_workspaces)
                {
                    EffectDecision::Confirm
                } else {
                    self.write_file
                }
            }
            EffectRequest::ExecCommand { command, cwd, .. } => {
                if self.blocked_command(command, cwd.as_deref()).is_some() {
                    return EffectDecision::Deny;
                }
                if self.exec_command != EffectDecision::Deny
                    && self.ask_first_command(command, cwd.as_deref()).is_some()
                {
                    return if self.wipes_too_much(command, cwd.as_deref()) {
                        EffectDecision::Deny
                    } else {
                        EffectDecision::Confirm
                    };
                }
                if !self.allowed_workspaces.is_empty() {
                    if let Some(c) = cwd {
                        if !path_under_workspace(c, &self.allowed_workspaces) {
                            return EffectDecision::Confirm;
                        }
                    }
                }
                self.exec_command
            }
            EffectRequest::PluginTool { plugin, tool, .. }
                if self.plugin_tool_always_confirms(plugin, tool) =>
            {
                if self.plugin_tool == EffectDecision::Deny {
                    EffectDecision::Deny
                } else {
                    EffectDecision::Confirm
                }
            }
            EffectRequest::PluginTool {
                read_only: true, ..
            } => {
                if self.plugin_tool == EffectDecision::Deny {
                    EffectDecision::Deny
                } else {
                    self.plugin_tool_read
                }
            }
            EffectRequest::PluginTool {
                read_only: false, ..
            } => self.plugin_tool,
            EffectRequest::SendMessage { .. } => self.send_message,
            EffectRequest::SelfRebuild { .. } => EffectDecision::Confirm,
            EffectRequest::FileAttach { path, .. } => {
                if is_hard_denied_secret_path(path) {
                    return EffectDecision::Deny;
                }
                if is_sensitive_target_path(path) {
                    return EffectDecision::Confirm;
                }
                if !self.allowed_workspaces.is_empty()
                    && !path_under_workspace(path, &self.allowed_workspaces)
                {
                    EffectDecision::Confirm
                } else {
                    EffectDecision::Auto
                }
            }
            EffectRequest::WebSearch { .. }
            | EffectRequest::WebSearchEx { .. }
            | EffectRequest::WebFetch { .. } => EffectDecision::Auto,
        }
    }
}

// ---------------------------------------------------------------------------
// Approval / outcome / audit types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApproval {
    pub id: String,
    pub created_at: String,
    pub session_id: String,
    pub request: EffectRequest,
    pub summary: String,
    pub risk: RiskTier,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    /// Set when the question is about deleting folders. `summary` says the same as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete: Option<DeleteCard>,
}

impl PendingApproval {
    /// True when this asks to delete the same folders as `old` in the same chat, so `old` no
    /// longer counts.
    pub fn replaces(&self, old: &Self) -> bool {
        let folders = |p: &Self| -> Option<Vec<String>> {
            let card = p.delete.as_ref()?;
            Some(card.items.iter().map(|item| item.name.clone()).collect())
        };
        self.delete.is_some() && old.session_id == self.session_id && folders(old) == folders(self)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectOutcome {
    pub ok: bool,
    pub status: String,
    pub output: String,
    pub audit_id: String,
}
