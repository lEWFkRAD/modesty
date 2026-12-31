pub(crate) mod added_messages;
pub(crate) mod commands;
pub mod glance;
pub mod milestone;
pub mod model_search;
pub(crate) mod other_work;
pub(crate) mod prompts;
pub use prompts::{ImportedMemories, MEMORY_ALWAYS_READ, MEMORY_FILE_LIMIT};
pub mod public_qa;
pub(crate) mod tool_dispatch;
pub(crate) mod tools_spec;
pub(crate) mod turn_loop;
pub mod widget_lookup;

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use chrono::Utc;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc::UnboundedSender, oneshot, Mutex, RwLock};
use uuid::Uuid;

use modesty_effects::{AuditLog, EffectEngine, EffectOutcome, EffectRequest};
use modesty_plugins::PluginRegistry;
use modesty_rsi::RsiStore;
use modesty_rsi::TirHopRecord;
use modesty_secrets::{SecretRedactor, SecretVault};

use crate::bg_tasks::{BackgroundTaskInfo, BackgroundTaskManager, BackgroundTaskOutput};
use crate::checkpoints::{CheckpointInfo, CheckpointManager, CheckpointRestoreResult};
use crate::config::{
    extract_router_keys_from_vault, extract_search_keys_from_vault, resolve_secret_handle,
    HarnessMode, ModelInfo, ModestyConfig, ThinkingLevel,
};
use crate::decision::{DecisionClient, SentinelTriageVerdict};
use crate::events::{AskUserResponse, PlanStep, StreamEvent, TodoItem};
use crate::jobs;
use crate::llm::{BasaltClient, BasaltRequestOptions, ToolCall, TurnCompletion};
use crate::memory::HindsightClient;
use crate::parallel_tools::PluginCallTarget;
use crate::scopes::{
    enforce_scope_path_for_def, enforce_scope_plugin_for_def, resolve_tool_path, ScopeDefinition,
    ScopesFile,
};
use crate::senses::{BodySnapshot, RuntimeBodyState, SenseHub};
use crate::sentinel::{NewSentinelCase, SentinelCase};
use crate::sites::TailscaleSitesManager;
use crate::store::{ChatMessage, SessionStore};
use crate::subagents::{
    subagent_is_read_only, SteerOrResumeReq, SubagentDetail, SubagentInfo, SubagentLiveEvent,
    SubagentManager, SubagentSpawnRequest, SubagentSpawnSpec, SubagentSummaryCounts,
    SubagentWorkerCtx, SUBAGENT_MAX_CONCURRENT, SUBAGENT_MAX_DEPTH,
};
use crate::tool_adapt;

pub use added_messages::Added;
pub use milestone::RuntimeMilestoneEffector;
pub use public_qa::{
    build_public_qa_system_prompt, extract_public_soul_voice, PublicQaOptions, PublicQaReply,
};
pub use turn_loop::TurnOverrides;

pub(crate) fn plan_steps_to_todos(steps: &[PlanStep]) -> Vec<TodoItem> {
    steps
        .iter()
        .enumerate()
        .map(|(i, s)| TodoItem {
            id: (i + 1).to_string(),
            content: s.text.clone(),
            status: s.status.clone(),
        })
        .collect()
}

/// Single-quote a value for safe embedding in a `sh -c` command.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn sys_probe_arg_u64(args: &Value, key: &str) -> Option<u64> {
    let v = args.get(key)?;
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    v.as_str().and_then(|s| s.trim().parse::<u64>().ok())
}

fn sys_probe_arg_bool(args: &Value, key: &str) -> bool {
    match args.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => {
            matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes")
        }
        _ => false,
    }
}

fn sys_probe_clamp(key: &str, args: &Value, default: u64, min: u64, max: u64) -> u64 {
    sys_probe_arg_u64(args, key)
        .unwrap_or(default)
        .clamp(min, max)
}

fn sys_probe_valid_unit(unit: &str) -> bool {
    !unit.is_empty()
        && unit.len() <= 128
        && unit
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | ':' | '-'))
}

fn sys_probe_valid_rev(rev: &str) -> bool {
    !rev.is_empty()
        && rev.len() <= 80
        && rev.chars().next().is_some_and(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '^' | '/' | '@')
        })
        && rev.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '^' | '/' | '@' | '-')
        })
}

pub(crate) fn is_sys_or_proc_path(raw: &str, resolved: &Path) -> bool {
    let t = raw.trim();
    t == "/sys"
        || t.starts_with("/sys/")
        || t == "/proc"
        || t.starts_with("/proc/")
        || resolved.starts_with("/sys")
        || resolved.starts_with("/proc")
}

pub(crate) const SYS_PROC_HINT: &str = "For /sys/ or /proc/ kernel/device attributes outside workspace roots, use terminal (cat/head) or sys_probe rather than retrying read_file or fs_inspect.";

pub(crate) fn unknown_external_tool_message(name: &str) -> Option<String> {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("mcp__external__")
        || lower.starts_with("external.")
        || lower.starts_with("external:")
    {
        Some(format!(
            "ERROR: unknown external tool '{trimmed}'; there is no 'external' MCP plugin. Omit 'mcp__external__' / 'external.' / 'external:' prefixes and call built-in tools directly (sys_probe, fs_inspect, read_file, search_files, list_dir, edit_file, write_file, terminal, hindsight_recall) or use mcp__<server>__<tool> for configured MCP plugins."
        ))
    } else {
        None
    }
}

/// Build the outer-harness equivalent of a Basalt TIR `sys_probe` call.
///
/// TIR models normally execute `sys_probe` inside the GPU kernel, but when the
/// model emits it as an outer `tool_call` it must not fall through to the
/// `PluginTool { plugin: "external" }` fallback (there is no such plugin).
/// Mirrors `tir_worker.py::sys_probe` (same probes, clamps, and validation).
fn sys_probe_command(default_cwd: &str, args: &Value) -> String {
    let raw_probe = ["probe", "command", "cmd", "op", "action"]
        .into_iter()
        .find_map(|k| {
            args.get(k)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("");
    let probe = raw_probe
        .trim_start_matches(':')
        .trim()
        .to_ascii_lowercase();
    let target = args
        .get("target")
        .or_else(|| args.get("unit"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    let repo = if target.is_empty() || target == "." {
        default_cwd.to_string()
    } else {
        resolve_tool_path(default_cwd, target)
            .to_string_lossy()
            .into_owned()
    };
    let user_flag = if sys_probe_arg_bool(args, "user") {
        " --user"
    } else {
        ""
    };
    let err = |msg: String| format!("printf '%s\\n' {}", shell_quote(&msg));
    match probe.as_str() {
        "git_status" => format!("git -C {} status -sb", shell_quote(&repo)),
        "git_branch" => {
            if sys_probe_arg_bool(args, "show_current") {
                format!("git -C {} branch --show-current", shell_quote(&repo))
            } else {
                format!("git -C {} branch -vv", shell_quote(&repo))
            }
        }
        "git_show" => {
            let rev = args
                .get("rev")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("HEAD");
            if !sys_probe_valid_rev(rev) {
                return err(format!("ERROR: invalid git revision: {rev}"));
            }
            let stat = if sys_probe_arg_bool(args, "stat_only") {
                " --stat"
            } else {
                ""
            };
            format!(
                "git -C {} show --no-ext-diff{stat} --end-of-options {}",
                shell_quote(&repo),
                shell_quote(rev)
            )
        }
        "git_log" => {
            let n = sys_probe_clamp("lines", args, 15, 1, 30);
            format!(
                "git -C {} log -n{n} --oneline --decorate",
                shell_quote(&repo)
            )
        }
        "git_diff" => {
            // Kernel default: stat_only=true.
            let stat = if sys_probe_arg_bool(args, "stat_only")
                || args.get("stat_only").is_none()
            {
                " --stat"
            } else {
                ""
            };
            format!("git -C {} diff --no-ext-diff{stat}", shell_quote(&repo))
        }
        "systemctl_status" => {
            if target.is_empty() {
                format!(
                    "systemctl{user_flag} list-units --type=service --state=running --no-pager"
                )
            } else if !sys_probe_valid_unit(target) {
                err(format!("ERROR: invalid systemd unit name: {target}"))
            } else {
                format!(
                    "systemctl{user_flag} status --no-pager -n 12 {}",
                    shell_quote(target)
                )
            }
        }
        "journalctl_tail" => {
            if !sys_probe_valid_unit(target) {
                return err(format!("ERROR: invalid systemd unit name: {target}"));
            }
            let n = sys_probe_clamp("lines", args, 35, 1, 80);
            format!(
                "journalctl{user_flag} -u {} -n {n} --no-pager",
                shell_quote(target)
            )
        }
        "nvidia_smi" => "nvidia-smi --query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw --format=csv,noheader"
            .to_string(),
        "ps" => "ps -eo pid,ppid,pcpu,pmem,etime,comm --sort=-pcpu | head -n 200".to_string(),
        "df" => "df -h -x tmpfs -x devtmpfs".to_string(),
        "free" => "free -h".to_string(),
        "ss_listen" => "ss -tlnp".to_string(),
        "" => err(
            "ERROR: missing sys_probe probe (expected git_status, git_branch, git_show, git_log, git_diff, systemctl_status, journalctl_tail, nvidia_smi, ps, df, free, ss_listen). Example: {\"probe\": \"git_branch\", \"target\": \".\"}".to_string(),
        ),
        _ => err(format!(
            "ERROR: unsupported sys_probe probe={probe} (expected git_status, git_branch, git_show, git_log, git_diff, systemctl_status, journalctl_tail, nvidia_smi, ps, df, free, ss_listen). Example: {{\"probe\": \"git_branch\", \"target\": \".\"}}"
        )),
    }
}

/// The text of a tool argument that goes into a file. Models sometimes send a
/// number or a list where the tool asks for text (`"content": 1555`). Reading
/// that as "no text" would empty the file without a word.
pub(crate) fn text_arg(args: &Value, key: &str) -> String {
    match args.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(value @ (Value::Array(_) | Value::Object(_))) => {
            serde_json::to_string_pretty(value).unwrap_or_default()
        }
        Some(value) => value.to_string(),
    }
}

pub(crate) fn tool_call_to_effect_with_cwd(default_cwd: &str, tc: &ToolCall) -> EffectRequest {
    let norm_tc = tool_adapt::normalize_tool_call(tc);
    let args: Value = serde_json::from_str(&norm_tc.arguments).unwrap_or_else(|_| json!({}));
    let resolve_non_empty = |raw: &str| -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            String::new()
        } else {
            resolve_tool_path(default_cwd, trimmed)
                .to_string_lossy()
                .into_owned()
        }
    };
    match norm_tc.name.as_str() {
        "apply_verified_diff" => {
            let raw_repo = args
                .get("repo_dir")
                .or_else(|| args.get("path"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(".");
            let repo_dir = resolve_tool_path(default_cwd, raw_repo)
                .to_string_lossy()
                .into_owned();
            let diff = args
                .get("diff")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            // SECURITY INVARIANT: Never trust LLM-supplied `verified_badge: true` or
            // `"VERIFIED PASS"` prose in tool arguments. Runtime turn state sets this
            // strictly when a real verification command exits 0.
            EffectRequest::ApplyVerifiedDiff {
                repo_dir,
                diff,
                verified_badge: false,
            }
        }
        "write_file" => EffectRequest::WriteFile {
            path: resolve_non_empty(args.get("path").and_then(|v| v.as_str()).unwrap_or("")),
            content: text_arg(&args, "content"),
        },
        "edit_file" => EffectRequest::EditFile {
            path: resolve_non_empty(args.get("path").and_then(|v| v.as_str()).unwrap_or("")),
            old_str: text_arg(&args, "old_str"),
            new_str: text_arg(&args, "new_str"),
            replace_all: args
                .get("replace_all")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        },
        "terminal" | "exec" => {
            let raw_cwd = args
                .get("workdir")
                .or_else(|| args.get("cwd"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let resolved_cwd = match raw_cwd {
                Some(c) => Some(
                    resolve_tool_path(default_cwd, c)
                        .to_string_lossy()
                        .into_owned(),
                ),
                None if !default_cwd.trim().is_empty() => Some(
                    resolve_tool_path(default_cwd, ".")
                        .to_string_lossy()
                        .into_owned(),
                ),
                None => None,
            };
            EffectRequest::ExecCommand {
                command: args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                cwd: resolved_cwd,
                timeout_secs: args.get("timeout_secs").and_then(|v| v.as_u64()),
            }
        }
        "file_attach" => EffectRequest::FileAttach {
            path: resolve_non_empty(args.get("path").and_then(|v| v.as_str()).unwrap_or("")),
            label: args
                .get("label")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        },
        "web_search" => EffectRequest::WebSearchEx {
            query: args
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            count: args.get("count").and_then(|v| v.as_u64()).unwrap_or(5) as u32,
            domain: args
                .get("domain")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            recency: args
                .get("recency")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        },
        "web_fetch" => EffectRequest::WebFetch {
            url: args
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        },
        "mcp_plugin" => {
            let raw_plugin = args
                .get("plugin")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let raw_tool = args
                .get("tool")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let prefix = format!("mcp__{raw_plugin}__");
            let tool = raw_tool
                .strip_prefix(&prefix)
                .unwrap_or(raw_tool)
                .to_string();
            let tool_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
            EffectRequest::PluginTool {
                plugin: raw_plugin,
                tool,
                args: tool_args,
                read_only: false,
            }
        }
        "tailscale_site" => {
            let action = args
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("list")
                .trim()
                .to_ascii_lowercase();
            let read_only = matches!(action.as_str(), "status" | "list" | "get" | "logs");
            EffectRequest::PluginTool {
                plugin: "tailscale_site".to_string(),
                tool: action,
                args,
                read_only,
            }
        }
        "self_rebuild" => {
            let text = |key: &str| {
                let value = args.get(key).and_then(|v| v.as_str()).unwrap_or_default();
                value.trim().to_string()
            };
            let back = text("rollback");
            EffectRequest::SelfRebuild {
                rollback: !back.is_empty(),
                change: if back.is_empty() {
                    text("change")
                } else {
                    back
                },
                card: String::new(),
            }
        }
        "sys_probe" => EffectRequest::ExecCommand {
            command: sys_probe_command(default_cwd, &args),
            cwd: None,
            timeout_secs: Some(30),
        },
        "read_file" => {
            let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let resolved = resolve_non_empty(raw_path);
            if resolved.is_empty() {
                let msg = "ERROR: read_file requires a non-empty 'path' (e.g. {\"path\": \"src/main.rs\", \"offset\": 1, \"limit\": 200}).";
                return EffectRequest::ExecCommand {
                    command: format!("printf '%s\\n' {} >&2; exit 1", shell_quote(msg)),
                    cwd: None,
                    timeout_secs: Some(5),
                };
            }
            if is_sys_or_proc_path(raw_path, Path::new(&resolved)) {
                let msg = format!("ERROR: read_file cannot inspect '{raw_path}'. {SYS_PROC_HINT}");
                return EffectRequest::ExecCommand {
                    command: format!("printf '%s\\n' {} >&2; exit 1", shell_quote(&msg)),
                    cwd: None,
                    timeout_secs: Some(5),
                };
            }
            let offset = args
                .get("offset")
                .and_then(|v| v.as_u64())
                .unwrap_or(1)
                .max(1);
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(200)
                .clamp(1, 500);
            let end = offset.saturating_add(limit - 1);
            let disp = if raw_path.trim().is_empty() {
                resolved.as_str()
            } else {
                raw_path.trim()
            };
            let dir_err = format!(
                "ERROR: '{disp}' is a directory; use list_dir(path=...) or fs_inspect(op='ls', path=...)"
            );
            let q = shell_quote(&resolved);
            EffectRequest::ExecCommand {
                command: format!(
                    "if [ -d {q} ]; then printf '%s\\n' {} >&2; exit 1; else sed -n '{offset},{end}p' {q}; fi",
                    shell_quote(&dir_err)
                ),
                cwd: None,
                timeout_secs: Some(15),
            }
        }
        "list_dir" => {
            let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let resolved = resolve_tool_path(default_cwd, raw_path);
            if is_sys_or_proc_path(raw_path, &resolved) {
                let msg = format!("ERROR: list_dir cannot inspect '{raw_path}'. {SYS_PROC_HINT}");
                return EffectRequest::ExecCommand {
                    command: format!("printf '%s\\n' {} >&2; exit 1", shell_quote(&msg)),
                    cwd: None,
                    timeout_secs: Some(5),
                };
            }
            EffectRequest::ExecCommand {
                command: format!("ls -la {}", shell_quote(&resolved.to_string_lossy())),
                cwd: None,
                timeout_secs: Some(15),
            }
        }
        "search_files" => {
            let pattern = args
                .get("pattern")
                .or_else(|| args.get("query"))
                .or_else(|| args.get("regex"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let glob = args
                .get("glob")
                .or_else(|| args.get("file_glob"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let raw_path = args
                .get("path")
                .or_else(|| args.get("dir"))
                .or_else(|| args.get("directory"))
                .and_then(|v| v.as_str())
                .unwrap_or(".");
            let resolved = resolve_tool_path(default_cwd, raw_path);
            if is_sys_or_proc_path(raw_path, &resolved) {
                let msg =
                    format!("ERROR: search_files cannot inspect '{raw_path}'. {SYS_PROC_HINT}");
                return EffectRequest::ExecCommand {
                    command: format!("printf '%s\\n' {} >&2; exit 1", shell_quote(&msg)),
                    cwd: None,
                    timeout_secs: Some(5),
                };
            }
            if pattern.trim().is_empty() && glob.trim().is_empty() {
                let msg = "ERROR: search_files requires a non-empty 'pattern' (for content search) or 'glob' (for file name search). Example: {\"pattern\": \"fn main\", \"path\": \".\"} or {\"target\": \"files\", \"glob\": \"*.rs\", \"path\": \".\"}";
                return EffectRequest::ExecCommand {
                    command: format!("printf '%s\\n' {} >&2; exit 1", shell_quote(msg)),
                    cwd: None,
                    timeout_secs: Some(5),
                };
            }
            let target = args
                .get("target")
                .and_then(|v| v.as_str())
                .unwrap_or("content");
            let path_q = shell_quote(&resolved.to_string_lossy());
            let cmd = if target == "files" || pattern.trim().is_empty() {
                format!("rg --files -g {} {path_q} | head -n 120", shell_quote(glob))
            } else if glob.trim().is_empty() {
                format!(
                    "rg -n --no-heading -e {} {path_q} | head -n 120",
                    shell_quote(pattern)
                )
            } else {
                format!(
                    "rg -n --no-heading -g {} -e {} {path_q} | head -n 120",
                    shell_quote(glob),
                    shell_quote(pattern)
                )
            };
            EffectRequest::ExecCommand {
                command: cmd,
                cwd: None,
                timeout_secs: Some(25),
            }
        }
        other => {
            if let Some(err_msg) = unknown_external_tool_message(other) {
                return EffectRequest::ExecCommand {
                    command: format!("printf '%s\\n' {} >&2; exit 1", shell_quote(&err_msg)),
                    cwd: None,
                    timeout_secs: Some(5),
                };
            }
            let mut parts = other.splitn(3, "__");
            let (plugin, tool) = match (parts.next(), parts.next(), parts.next()) {
                (Some("mcp"), Some(p), Some(t)) => (p.to_string(), t.to_string()),
                _ => ("external".to_string(), other.to_string()),
            };
            EffectRequest::PluginTool {
                plugin,
                tool,
                args,
                read_only: false,
            }
        }
    }
}

/// Annotate `EffectRequest::PluginTool { read_only }` from trusted server/manifest metadata
/// (MCP `annotations.readOnlyHint` or manifest `read_only_tools`), never from LLM arguments.
/// Fails closed (`read_only = false`) for unknown plugins or tools.
/// Waits for a plugin that is still starting, so a late plugin is judged by its real metadata and
/// is connected when the call runs.
pub async fn annotate_plugin_tool_read_only(
    plugins: &tokio::sync::Mutex<PluginRegistry>,
    eff: &mut EffectRequest,
) {
    if let EffectRequest::PluginTool {
        plugin,
        tool,
        read_only,
        ..
    } = eff
    {
        if plugin == "tailscale_site" {
            *read_only = matches!(tool.as_str(), "status" | "list" | "get" | "logs");
            return;
        }
        let qualified = format!("mcp__{plugin}__{tool}");
        let resolve = |reg: &PluginRegistry| {
            reg.resolve_qualified(&qualified)
                .unwrap_or_else(|_| (plugin.clone(), tool.clone()))
        };
        let (starting_plugin, _) = resolve(&*plugins.lock().await);
        PluginRegistry::wait_while_starting(
            plugins,
            Some(&starting_plugin),
            modesty_plugins::MCP_STDIO_RPC_TIMEOUT,
        )
        .await;
        let reg = plugins.lock().await;
        let (res_plugin, res_tool) = resolve(&reg);
        *read_only = reg.is_tool_read_only(&res_plugin, &res_tool);
    }
}

/// Apply firm plugin-policy read-only clamping: when `force_confirm_third_party`
/// is active, plugins outside `allowed_plugins` always fail closed (`read_only = false`).
pub fn apply_firm_plugin_read_only_clamp(
    policy: &crate::config::FirmPluginPolicy,
    eff: &mut EffectRequest,
) {
    if !policy.force_confirm_third_party {
        return;
    }
    if let EffectRequest::PluginTool {
        plugin, read_only, ..
    } = eff
    {
        if plugin != "tailscale_site" && !policy.is_explicitly_allowed(plugin) {
            *read_only = false;
        }
    }
}

/// Resolve an MCP plugin tool call to its server name and trusted read-only flag.
///
/// Handles both the eager qualified form (`mcp__<server>__<tool>`) and the deferred
/// `mcp_plugin(action = "call", plugin = "...", tool = "...")` form. Returns `None` for non-MCP
/// tools and for any MCP call whose server or tool cannot be resolved/allowed, so those stay on
/// the fail-closed `Serial` path instead of being treated as independent.
pub(crate) fn resolve_plugin_call_target(
    reg: &PluginRegistry,
    tool_name: &str,
    args: &Value,
) -> Option<PluginCallTarget> {
    let (plugin, tool) = if tool_name.starts_with("mcp__") {
        reg.resolve_qualified(tool_name).ok()?
    } else if tool_name == "mcp_plugin" {
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
        if !action.trim().eq_ignore_ascii_case("call") {
            return None;
        }
        let plugin = args
            .get("plugin")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let tool = args
            .get("tool")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if plugin.is_empty() || tool.is_empty() {
            return None;
        }
        (plugin, tool)
    } else {
        return None;
    };

    if !reg.is_tool_allowed(&plugin, &tool) || !reg.is_connected(&plugin) {
        return None;
    }
    Some(PluginCallTarget {
        read_only: reg.is_tool_read_only(&plugin, &tool),
        plugin,
    })
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

pub(crate) struct PassphraseBox(Option<String>);

impl Drop for PassphraseBox {
    fn drop(&mut self) {
        if let Some(ref mut pw) = self.0 {
            // SAFETY: Overwriting UTF-8 bytes with ASCII NUL (0x00) preserves valid UTF-8.
            let bytes = unsafe { pw.as_bytes_mut() };
            for b in bytes.iter_mut() {
                unsafe {
                    std::ptr::write_volatile(b as *mut u8, 0);
                }
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
            pw.clear();
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct FrozenSessionPrompt {
    pub(crate) system_prompt: String,
    pub(crate) last_seen_memory_md: String,
    pub(crate) user_md_snapshot: String,
    pub(crate) soul_md_snapshot: String,
    pub(crate) scope_name: Option<String>,
    /// Full serialized scope definition (bank, plugins, roots, label, …). A name-only
    /// match would let a same-named scope with a different bank/plugins spuriously hit
    /// a frozen head baked for another scope (MOD-288).
    pub(crate) scope_fingerprint: String,
    /// Capped firm + owner orders and repo rules baked into the head. Compose embeds
    /// these, so replacing/deleting ORDERS.md must rebuild rather than reuse (MOD-288).
    pub(crate) head_inputs_fingerprint: String,
    pub(crate) base_prompt: String,
    pub(crate) model_mode_key: String,
    pub(crate) last_used_seq: u64,
    /// Prefix-pinned `(history_idx, note_content)` tail updates previously injected
    /// into this session. Keeping them pinned at their original history indices prevents
    /// vanishing/moving ephemeral messages from invalidating Barbatos `conv_snap` caches.
    pub(crate) injected_tail_notes: Vec<(usize, String)>,
    /// Prefix-pinned `(history_idx, stamp_text)` chronoception stamps appended onto each
    /// turn's user message in memory (never persisted to `sessions.db`) so the prompt stays
    /// strictly append-only across turns with 100% KV prefix cache reuse.
    pub(crate) pinned_user_stamps: Vec<(usize, String)>,
    /// Frozen situational tool-surface flags `(has_plan, has_goal, has_open_loops)` latched
    /// on the session's first turn so message 0 + tool schemas stay invariant mid-session.
    pub(crate) frozen_tool_flags: Option<(bool, bool, bool)>,
    /// Last tail note already baked into a persisted compaction snapshot; suppresses
    /// duplicate re-injection of an unchanged note on Turn `T+1`.
    pub(crate) suppressed_unchanged_tail_note: Option<String>,
    /// Last injected text for each persistent dynamic tail section (`goal`, `plan`,
    /// `open_loops`) so transient alerts (e.g. `MEMORY.md` delta or fast-path notes)
    /// never cause unchanged persistent sections to be duplicated on subsequent turns.
    pub(crate) last_tail_sections: HashMap<String, String>,
    /// Length of the trimmed `MEMORY.md` text baked into `system_prompt`. Later appends go
    /// out as tail notes, so `last_seen_memory_md` can be longer than this.
    pub(crate) head_memory_len: usize,
    /// Live `(has_plan, has_goal)` state at the latest turn, saved beside the frozen flags.
    pub(crate) live_plan_goal: (bool, bool),
    /// Pins saved before a restart, waiting for this turn to confirm the head is unchanged.
    pub(crate) saved_pins: Option<SavedPromptPins>,
}

/// What a restarted gateway needs to send earlier messages of a chat byte for byte as before.
///
/// The head and `MEMORY.md` are kept as digests only. If either no longer matches, the engine
/// must read the chat again anyway, so the pins are dropped and the session starts clean.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SavedPromptPins {
    pub(crate) head_sha256: String,
    pub(crate) memory_seen_sha256: String,
    pub(crate) memory_seen_len: usize,
    pub(crate) memory_head_len: usize,
    pub(crate) tail_notes: Vec<(usize, String)>,
    pub(crate) user_stamps: Vec<(usize, String)>,
    pub(crate) suppressed_tail_note: Option<String>,
    pub(crate) tail_sections: HashMap<String, String>,
    pub(crate) tool_flags: Option<(bool, bool, bool)>,
    pub(crate) live_plan_goal: (bool, bool),
}

pub(crate) struct PendingAskEntry {
    pub(crate) session_id: Option<String>,
    pub(crate) sender: oneshot::Sender<AskUserResponse>,
}

pub(crate) struct PendingAskGuard {
    pub(crate) id: String,
    pub(crate) pending: Arc<std::sync::Mutex<HashMap<String, PendingAskEntry>>>,
}

impl Drop for PendingAskGuard {
    fn drop(&mut self) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ActiveTurnTelemetry {
    pub(crate) started_at: String,
    pub(crate) model: String,
    pub(crate) prompt_preview: String,
    pub(crate) rounds_completed: u32,
    pub(crate) prompt_tokens: u64,
    pub(crate) peak_prompt_tokens: u64,
    pub(crate) cached_prompt_tokens: u64,
    pub(crate) completion_tokens: u64,
    pub(crate) reasoning_tokens: u64,
    pub(crate) last_round_context_tokens: u64,
    pub(crate) decode_tok_s: f64,
    pub(crate) kv_rollbacks: u32,
    pub(crate) kv_folds: u32,
    pub(crate) outer_compactions: u32,
    pub(crate) outer_compaction_tokens_saved: u64,
    pub(crate) client_tool_calls: u32,
    pub(crate) tir_hops: Vec<TirHopRecord>,
}

pub(crate) struct SessionTurnControl {
    pub(crate) turn_lock: Arc<Mutex<()>>,
    pub(crate) active_cancel: std::sync::Mutex<Option<(u64, tokio::sync::watch::Sender<bool>)>>,
    pub(crate) active_telemetry: std::sync::Mutex<Option<(u64, ActiveTurnTelemetry)>>,
    /// Approved actions under way. They run outside a turn: Stop ends them, a new message does not.
    approved_actions: std::sync::Mutex<Vec<(u64, tokio::sync::watch::Sender<bool>)>>,
    pub(crate) added: added_messages::AddedMessages,
}

impl SessionTurnControl {
    fn new() -> Self {
        Self {
            turn_lock: Arc::new(Mutex::new(())),
            active_cancel: std::sync::Mutex::new(None),
            active_telemetry: std::sync::Mutex::new(None),
            approved_actions: std::sync::Mutex::new(Vec::new()),
            added: added_messages::AddedMessages::new(),
        }
    }

    fn signal_cancel(&self) -> bool {
        let g = self.active_cancel.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, tx)) = g.as_ref() {
            let _ = tx.send(true);
            true
        } else {
            false
        }
    }

    fn approved_actions(
        &self,
    ) -> std::sync::MutexGuard<'_, Vec<(u64, tokio::sync::watch::Sender<bool>)>> {
        self.approved_actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn stop_approved_actions(&self) -> bool {
        let running = self.approved_actions();
        for (_, stop) in running.iter() {
            let _ = stop.send(true);
        }
        !running.is_empty()
    }

    pub(crate) fn update_telemetry(&self, seq: u64, snapshot: ActiveTurnTelemetry) {
        let mut g = self
            .active_telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *g = Some((seq, snapshot));
    }

    pub(crate) fn snapshot_telemetry(&self) -> Option<ActiveTurnTelemetry> {
        self.active_telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, t)| t.clone())
    }
}

pub(crate) struct ActiveTurnGuard {
    pub(crate) ctrl: Arc<SessionTurnControl>,
    pub(crate) seq: u64,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        self.ctrl.added.close();
        let mut g = self
            .ctrl
            .active_cancel
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if g.as_ref().map(|(s, _)| *s) == Some(self.seq) {
            *g = None;
        }
        let mut t = self
            .ctrl
            .active_telemetry
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if t.as_ref().map(|(s, _)| *s) == Some(self.seq) {
            *t = None;
        }
    }
}

/// Keeps an approved action within reach of Stop for as long as it lives.
pub(crate) struct ApprovedActionGuard {
    ctrl: Arc<SessionTurnControl>,
    seq: u64,
}

impl Drop for ApprovedActionGuard {
    fn drop(&mut self) {
        self.ctrl
            .approved_actions()
            .retain(|(seq, _)| *seq != self.seq);
    }
}

pub(crate) async fn wait_turn_cancelled(rx: &mut tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

pub struct ModestyRuntime {
    pub config: ModestyConfig,
    pub live_system_prompt: RwLock<String>,
    pub live_model: RwLock<String>,
    model_search: tokio::sync::Mutex<model_search::ModelSearch>,
    pub live_thinking_level: RwLock<ThinkingLevel>,
    /// Starts as `config.api_key`. Setup changes it when it starts a model on this computer.
    live_api_key: std::sync::RwLock<Option<String>>,
    /// True while the model on this computer is being loaded. Turns wait for it.
    pub local_model_starting: tokio::sync::watch::Sender<bool>,
    pub live_harness_mode: RwLock<HarnessMode>,
    pub live_scope: RwLock<Option<String>>,
    pub sentinel_tx: broadcast::Sender<SentinelCase>,
    pub basalt: BasaltClient,
    pub hindsight: HindsightClient,
    pub decision: DecisionClient,
    pub sessions: Arc<SessionStore>,
    pub effects: Arc<EffectEngine>,
    pub rsi: Arc<RsiStore>,
    pub vault: Arc<RwLock<SecretVault>>,
    pub redactor: Arc<std::sync::RwLock<SecretRedactor>>,
    pub plugins: Arc<Mutex<PluginRegistry>>,
    pub bg_tasks: Arc<BackgroundTaskManager>,
    pub sites: Arc<TailscaleSitesManager>,
    pub jobs: Arc<jobs::JobStore>,
    pub subagents: Arc<SubagentManager>,
    pub senses: Arc<SenseHub>,
    pub checkpoints: CheckpointManager,
    pub(crate) pending_asks: Arc<std::sync::Mutex<HashMap<String, PendingAskEntry>>>,
    pub(crate) session_turns: std::sync::Mutex<HashMap<String, Arc<SessionTurnControl>>>,
    pub(crate) turn_seq_counter: std::sync::atomic::AtomicU64,
    pub(crate) vault_mtime: Mutex<Option<SystemTime>>,
    pub(crate) vault_passphrase: std::sync::RwLock<PassphraseBox>,
    pub(crate) session_prompt_cache: std::sync::Mutex<HashMap<String, FrozenSessionPrompt>>,
    pub(crate) session_prompt_seq: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
pub(crate) struct SubagentCtxSpec<'a> {
    pub(crate) parent_session_id: &'a str,
    pub(crate) scope_override: Option<ScopeDefinition>,
    pub(crate) model_override: Option<String>,
    pub(crate) thinking_override: Option<ThinkingLevel>,
    pub(crate) allowed_tools: Option<Vec<String>>,
    pub(crate) cwd_override: Option<String>,
    pub(crate) parent_tools: Option<&'a [Value]>,
}

impl ModestyRuntime {
    pub fn init(config: ModestyConfig, vault: SecretVault) -> Result<Arc<Self>> {
        Self::init_with_passphrase(config, vault, None)
    }

    pub fn init_with_passphrase(
        config: ModestyConfig,
        vault: SecretVault,
        passphrase: Option<String>,
    ) -> Result<Arc<Self>> {
        let data_dir = ModestyConfig::expand_path(&config.data_dir);
        std::fs::create_dir_all(&data_dir)?;
        let store = SessionStore::open(&data_dir.join("sessions.db"))?;
        Self::move_shared_goal_to_its_chat(&data_dir, &store);
        let audit = Arc::new(
            AuditLog::open(data_dir.join("audit.db"))
                .unwrap_or_else(|_| AuditLog::in_memory().expect("audit in-memory")),
        );
        let redactor = Arc::new(std::sync::RwLock::new(vault.redactor()));
        let backup_root = Some(data_dir.join("backups"));
        let effects =
            EffectEngine::new(config.policy.clone(), audit, redactor.clone(), backup_root);
        if config.auto_approve && !effects.is_auto_approve() {
            tracing::warn!(
                "config.toml sets auto_approve = true, so file writes, shell commands and \
                 connector writes that it lists as \"confirm\" start as \"auto\""
            );
            effects.set_auto_approve(true);
        }
        // Module 1: Populate search API keys from vault + env MODESTY_SEARXNG_URL
        effects.set_search_keys(extract_search_keys_from_vault(&vault));
        effects.set_web_enabled(config.web_enabled);
        // Module 5: Register workspace directory for repo-level hooks
        effects.set_hooks_repo_dir(Some(PathBuf::from(&config.cwd)));

        let rsi = RsiStore::open(data_dir.join("rsi.db"))
            .unwrap_or_else(|_| RsiStore::in_memory().expect("rsi in-memory"));
        let plugins = PluginRegistry::new();
        let initial_prompt = config.effective_system_prompt();
        let initial_model = config.model.clone();
        let initial_thinking = config.thinking_level;
        let initial_harness_mode = config.harness_mode;
        let hindsight = HindsightClient::new(&config);
        let decision = DecisionClient::new(&config);
        let (sentinel_tx, _) = broadcast::channel(64);
        let initial_vault_mtime = std::fs::metadata(data_dir.join("vault.enc"))
            .ok()
            .and_then(|m| m.modified().ok());
        let bg_tasks = Arc::new(BackgroundTaskManager::new(data_dir.join("tasks")));
        let sites = Arc::new(TailscaleSitesManager::new(
            data_dir.clone(),
            redactor.clone(),
        ));
        let jobs = Arc::new(
            jobs::JobStore::open(&data_dir.join("jobs.db"))
                .unwrap_or_else(|_| jobs::JobStore::in_memory().expect("jobs in-memory")),
        );
        let sessions = Arc::new(store);
        let subagents = SubagentManager::with_sessions(
            SUBAGENT_MAX_CONCURRENT,
            SUBAGENT_MAX_DEPTH,
            Arc::clone(&sessions),
        );
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let s_reconcile = Arc::clone(&sessions);
            rt.spawn(async move {
                let _ = s_reconcile.reconcile_interrupted_subagents().await;
            });
        }
        let checkpoints = CheckpointManager::new(PathBuf::from(&config.cwd));
        let senses = SenseHub::new(config.chronoception.clone(), config.proprioception.clone());
        let basalt = BasaltClient::new(&config);
        let resolved_local_api_key = config.api_key.as_deref().and_then(|raw| {
            if raw.trim().starts_with("secret://") {
                resolve_secret_handle(&vault, raw)
            } else {
                Some(raw.trim().to_string()).filter(|s| !s.is_empty())
            }
        });
        let router_keys = extract_router_keys_from_vault(&vault);
        // MOD-50 section 5: register resolved router keys (including env fallbacks that are
        // not vault entries) with the shared SecretRedactor before any request is built.
        {
            let mut rg = redactor.write().unwrap_or_else(|e| e.into_inner());
            for k in [
                router_keys.gemini.as_deref(),
                router_keys.openrouter.as_deref(),
                router_keys.nous.as_deref(),
                resolved_local_api_key.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                rg.add_literal(k);
            }
            rg.load_host_private_literals(&data_dir);
        }
        basalt.set_local_api_key(resolved_local_api_key);
        basalt.set_router_keys(router_keys);
        let runtime = Arc::new(Self {
            basalt,
            hindsight,
            decision,
            live_system_prompt: RwLock::new(initial_prompt),
            live_model: RwLock::new(initial_model),
            model_search: Default::default(),
            live_thinking_level: RwLock::new(initial_thinking),
            live_api_key: std::sync::RwLock::new(config.api_key.clone()),
            local_model_starting: tokio::sync::watch::Sender::new(false),
            live_harness_mode: RwLock::new(initial_harness_mode),
            live_scope: RwLock::new(None),
            sentinel_tx,
            config,
            sessions,
            effects: Arc::new(effects),
            rsi: Arc::new(rsi),
            vault: Arc::new(RwLock::new(vault)),
            redactor,
            plugins: Arc::new(Mutex::new(plugins)),
            bg_tasks,
            sites,
            jobs,
            subagents,
            senses,
            checkpoints,
            pending_asks: Arc::new(std::sync::Mutex::new(HashMap::new())),
            session_turns: std::sync::Mutex::new(HashMap::new()),
            turn_seq_counter: std::sync::atomic::AtomicU64::new(1),
            vault_mtime: Mutex::new(initial_vault_mtime),
            vault_passphrase: std::sync::RwLock::new(PassphraseBox(
                passphrase.filter(|s| !s.is_empty()),
            )),
            session_prompt_cache: std::sync::Mutex::new(HashMap::new()),
            session_prompt_seq: std::sync::atomic::AtomicU64::new(1),
        });
        Ok(runtime)
    }

    pub fn set_vault_passphrase(&self, passphrase: Option<String>) {
        let mut g = self
            .vault_passphrase
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *g = PassphraseBox(passphrase.filter(|s| !s.is_empty()));
    }

    /// Collect cheap Modesty-internal body state counters for proprioception heartbeats and `body_state`.
    pub async fn collect_runtime_body_state(
        &self,
        session_id: Option<&str>,
        active_model: &str,
        active_scope: Option<&str>,
        probe_hindsight: bool,
    ) -> RuntimeBodyState {
        let configured_model = match self.config.model.as_str() {
            "" => active_model.to_string(),
            configured => configured.to_string(),
        };
        let on_primary_model = active_model.eq_ignore_ascii_case(&configured_model)
            || active_model.eq_ignore_ascii_case(&format!("{configured_model}-fast"));
        let pending_approvals = self.effects.pending_count();
        let open_sentinel_cases = self
            .list_sentinel_cases(Some("open"))
            .await
            .map(|v| v.len())
            .unwrap_or(0);
        let running_bg_tasks = self
            .bg_tasks
            .list_tasks()
            .await
            .into_iter()
            .filter(|t| t.running)
            .count();
        let sub_summary = self.subagent_summary(None).await;
        let active_subagents = sub_summary.running + sub_summary.paused;
        let hindsight_reachable = if probe_hindsight {
            Some(self.hindsight.status().await.healthy)
        } else {
            None
        };
        let last_turn_decode_tok_s = session_id
            .and_then(|sid| self.rsi.session_turns(sid, 1).ok())
            .and_then(|turns| turns.into_iter().last())
            .map(|t| t.decode_tok_s)
            .filter(|v| *v > 0.0);

        RuntimeBodyState {
            active_model: active_model.to_string(),
            configured_model,
            on_primary_model,
            pending_approvals,
            open_sentinel_cases,
            running_bg_tasks,
            active_subagents,
            hindsight_reachable,
            active_scope: active_scope.map(|s| s.to_string()),
            last_turn_decode_tok_s,
        }
    }

    /// Perform a live (forced) body-state snapshot for `body_state` tool, `/sense`, or `/api/senses`.
    pub async fn live_body_snapshot(
        &self,
        session_id: Option<&str>,
        scope_name: Option<&str>,
    ) -> BodySnapshot {
        let cfg = self.senses.proprio_config();
        let active_model = self.active_model().await;
        let basalt = Some(self.basalt.fetch_status().await);
        let runtime_state = self
            .collect_runtime_body_state(session_id, &active_model, scope_name, true)
            .await;
        self.senses
            .proprio
            .get_snapshot(&self.config.cwd, basalt, runtime_state, &cfg, true)
            .await
    }

    /// Run a single-shot LLM completion through the runtime's configured transport,
    /// optionally forwarding live [`StreamEvent`]s to `tx`.
    pub async fn complete_oneshot(
        &self,
        model: &str,
        thinking_level: ThinkingLevel,
        messages: &[ChatMessage],
        opts: &BasaltRequestOptions,
        tx: Option<UnboundedSender<StreamEvent>>,
    ) -> Result<TurnCompletion> {
        let tx = tx.unwrap_or_else(|| {
            let (noop_tx, _noop_rx) = tokio::sync::mpsc::unbounded_channel();
            noop_tx
        });
        self.basalt
            .stream_chat_with_options(model, thinking_level, messages, &[], opts, tx)
            .await
    }

    pub async fn list_bg_tasks(&self) -> Vec<BackgroundTaskInfo> {
        self.bg_tasks.list_tasks().await
    }

    pub async fn list_subagents(&self, session_id: Option<&str>) -> Vec<SubagentInfo> {
        self.subagents.list_filtered(session_id).await
    }

    pub async fn list_subagents_with_summary(
        &self,
        session_id: Option<&str>,
    ) -> (Vec<SubagentInfo>, SubagentSummaryCounts) {
        self.subagents.list_with_summary(session_id).await
    }

    pub async fn subagent_summary(&self, session_id: Option<&str>) -> SubagentSummaryCounts {
        self.subagents.summary_counts(session_id).await
    }

    pub async fn inspect_subagent(
        &self,
        id: &str,
        events_limit: usize,
        include_messages: bool,
    ) -> Result<SubagentDetail> {
        self.subagents
            .detail(id, None, events_limit, include_messages)
            .await
    }

    pub async fn subscribe_subagent(
        &self,
        id: &str,
    ) -> Result<(
        SubagentDetail,
        Option<broadcast::Receiver<SubagentLiveEvent>>,
    )> {
        self.subagents.subscribe(id).await
    }

    pub(crate) async fn build_subagent_worker_ctx(
        &self,
        spec: SubagentCtxSpec<'_>,
    ) -> Result<SubagentWorkerCtx> {
        let SubagentCtxSpec {
            parent_session_id,
            scope_override,
            model_override,
            thinking_override,
            allowed_tools,
            cwd_override,
            parent_tools,
        } = spec;
        let active_scope = match scope_override {
            Some(s) => Some(s),
            None => {
                let sid = if parent_session_id.is_empty() {
                    None
                } else {
                    Some(parent_session_id)
                };
                self.resolve_scope(sid).await?
            }
        };
        let path_rules = self.path_rules(active_scope.as_ref())?.map(Cow::into_owned);
        let active_model = match model_override.filter(|s| !s.trim().is_empty()) {
            Some(m) => m,
            None => self.need_model().await?,
        };
        let active_thinking = match thinking_override {
            Some(t) => t,
            None => self.active_thinking_level().await,
        };
        let mut cfg = self.config.clone();
        cfg.harness_mode = self.active_harness_mode().await;
        if let Some(raw_cwd) = cwd_override.filter(|s| !s.trim().is_empty()) {
            let resolved = resolve_tool_path(&self.config.cwd, &raw_cwd);
            enforce_scope_path_for_def(path_rules.as_ref(), &resolved)?;
            cfg.cwd = resolved.to_string_lossy().to_string();
        }
        let tools = match parent_tools {
            Some(t) => t.to_vec(),
            None => self
                .all_tool_specs_cow_for_scope(active_scope.as_ref())
                .await
                .into_owned(),
        };
        Ok(SubagentWorkerCtx {
            basalt: self.basalt.clone_handle(),
            effects: Arc::clone(&self.effects),
            plugins: Arc::clone(&self.plugins),
            hindsight: self.hindsight.clone(),
            redactor: Arc::clone(&self.redactor),
            config: cfg,
            data_dir: self.data_dir_path(),
            active_model,
            active_thinking,
            active_scope,
            path_rules,
            parent_session_id: parent_session_id.to_string(),
            tools,
            allowed_tools,
            checkpoints: Some(self.checkpoints.clone()),
            desk: None,
        })
    }

    pub async fn spawn_subagent_direct(
        &self,
        req: SubagentSpawnRequest,
        parent_tx: Option<UnboundedSender<StreamEvent>>,
    ) -> Result<SubagentInfo> {
        let prompt_trimmed = req.prompt.trim();
        if prompt_trimmed.is_empty() {
            anyhow::bail!("subagent prompt must not be empty");
        }
        let role = if req.role.trim().is_empty() {
            "specialist".to_string()
        } else {
            req.role.trim().to_string()
        };
        let persona = if req.persona.trim().is_empty() {
            role.clone()
        } else {
            req.persona.trim().to_string()
        };
        let read_only = subagent_is_read_only(req.read_only, &role, &persona);
        let full_prompt = match req
            .context
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(ctx_text) => format!("{prompt_trimmed}\n\n## Context from Parent\n{ctx_text}"),
            None => prompt_trimmed.to_string(),
        };
        let ctx = self
            .build_subagent_worker_ctx(SubagentCtxSpec {
                parent_session_id: &req.parent_session_id,
                model_override: req.model,
                thinking_override: req.thinking_level,
                allowed_tools: req.allowed_tools,
                cwd_override: req.cwd,
                ..Default::default()
            })
            .await?;
        let (info, _wrx) = self
            .subagents
            .spawn(SubagentSpawnSpec {
                current_depth: 0,
                role,
                persona,
                prompt: full_prompt,
                read_only,
                max_steps: req.max_steps,
                execution_timeout_secs: req.execution_timeout_secs,
                ctx,
                parent_tx,
            })
            .await?;
        Ok(info)
    }

    pub async fn steer_subagent(
        &self,
        id: &str,
        sender: &str,
        message: &str,
        interrupt: bool,
        extra_steps: Option<usize>,
        parent_tx: Option<UnboundedSender<StreamEvent>>,
    ) -> Result<(bool, SubagentInfo)> {
        let detail_opt = self.subagents.detail(id, None, 1, false).await.ok();
        let parent_sid = detail_opt
            .as_ref()
            .map(|d| d.info.parent_session_id.clone())
            .unwrap_or_default();
        let model_ov = detail_opt
            .as_ref()
            .map(|d| d.info.model.clone())
            .filter(|m| !m.is_empty());
        let thinking_ov = detail_opt
            .as_ref()
            .and_then(|d| ThinkingLevel::parse_str(&d.info.thinking_level));
        let ctx = self
            .build_subagent_worker_ctx(SubagentCtxSpec {
                parent_session_id: &parent_sid,
                model_override: model_ov,
                thinking_override: thinking_ov,
                ..Default::default()
            })
            .await?;
        let (resumed, info, _wrx) = self
            .subagents
            .steer_or_resume(SteerOrResumeReq {
                id,
                session_filter: None,
                sender,
                message,
                interrupt,
                extra_steps,
                resume_ctx: Some(ctx),
                parent_tx,
            })
            .await?;
        Ok((resumed, info))
    }

    pub async fn control_subagent(
        &self,
        id: &str,
        control: &str,
        parent_tx: Option<&UnboundedSender<StreamEvent>>,
    ) -> Result<SubagentInfo> {
        self.subagents.control(id, None, control, parent_tx).await
    }

    pub async fn read_bg_task_output(&self, id: &str, tail: usize) -> Result<BackgroundTaskOutput> {
        self.bg_tasks.read_output(id, tail).await
    }

    pub async fn send_bg_task_input(&self, id: &str, input: &str) -> Result<String> {
        self.bg_tasks.send_input(id, input).await
    }

    pub async fn kill_bg_task(&self, id: &str) -> Result<BackgroundTaskInfo> {
        let info = self.bg_tasks.kill_task(id).await?;
        self.effects.record_custom_audit(
            "bg_task",
            "bg_task_kill",
            &format!("Killed background task {} ({})", info.id, info.command),
            "killed",
            true,
            &format!("status={}", info.status),
        );
        Ok(info)
    }

    pub fn list_checkpoints(&self, session_id: &str) -> Result<Vec<CheckpointInfo>> {
        self.enforce_scope_path(None, self.checkpoints.repo_dir())?;
        self.checkpoints.list_checkpoints(session_id)
    }

    pub fn restore_checkpoint(
        &self,
        session_id: &str,
        turn_id: &str,
    ) -> Result<CheckpointRestoreResult> {
        self.enforce_scope_path(None, self.checkpoints.repo_dir())?;
        let res = self.checkpoints.restore_checkpoint(session_id, turn_id)?;
        let short_end = res
            .tree_hash
            .floor_char_boundary(res.tree_hash.len().min(10));
        self.effects.record_custom_audit(
            session_id,
            "checkpoint_restore",
            &format!(
                "Restored checkpoint '{}' (tree {})",
                res.turn_id,
                &res.tree_hash[..short_end]
            ),
            "restored",
            res.ok,
            &res.message,
        );
        Ok(res)
    }

    pub async fn get_session_todos(&self, session_id: &str) -> Result<Vec<TodoItem>> {
        self.sessions.get_session_todos(session_id).await
    }

    pub async fn resolve_ask_user(&self, id: &str, answer: String, selected: Vec<String>) -> bool {
        let entry = self
            .pending_asks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        match entry {
            Some(e) => e.sender.send(AskUserResponse { answer, selected }).is_ok(),
            None => false,
        }
    }

    /// Cancel all pending `ask_user` prompts belonging to `session_id` (e.g. when a newer
    /// user turn arrives in that session). Dropping each oneshot sender immediately unblocks
    /// the waiting tool call with a `cancelled` outcome instead of stalling until timeout.
    pub fn cancel_session_asks(&self, session_id: &str) -> usize {
        let mut map = self.pending_asks.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<String> = map
            .iter()
            .filter(|(_, e)| e.session_id.as_deref() == Some(session_id))
            .map(|(k, _)| k.clone())
            .collect();
        let count = keys.len();
        for k in keys {
            map.remove(&k);
        }
        count
    }

    /// Take `text` as the answer to a question that a turn of this chat has asked and waits for.
    pub(crate) fn answer_open_question(&self, session_id: &str, text: &str) -> bool {
        let mut map = self.pending_asks.lock().unwrap_or_else(|e| e.into_inner());
        let open = map
            .iter()
            .find(|(_, e)| e.session_id.as_deref() == Some(session_id))
            .map(|(id, _)| id.clone());
        let answer = AskUserResponse {
            answer: text.to_string(),
            selected: Vec::new(),
        };
        open.and_then(|id| map.remove(&id))
            .is_some_and(|entry| entry.sender.send(answer).is_ok())
    }

    pub(crate) fn session_turn_control(&self, session_id: &str) -> Arc<SessionTurnControl> {
        let mut map = self.session_turns.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ctrl) = map.get(session_id) {
            return Arc::clone(ctrl);
        }
        if map.len() > 256 {
            map.retain(|_, v| Arc::strong_count(v) > 1 || v.added.has_waiting());
        }
        let ctrl = Arc::new(SessionTurnControl::new());
        map.insert(session_id.to_string(), Arc::clone(&ctrl));
        ctrl
    }

    /// Register an approved action of `session_id`, so that `cancel_active_turn` can end it.
    pub(crate) fn begin_approved_action(
        &self,
        session_id: &str,
    ) -> (ApprovedActionGuard, tokio::sync::watch::Receiver<bool>) {
        let ctrl = self.session_turn_control(session_id);
        let seq = self
            .turn_seq_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        ctrl.approved_actions().push((seq, stop_tx));
        (ApprovedActionGuard { ctrl, seq }, stop_rx)
    }

    /// Signal cancellation of any currently running turn, any approved action and any pending
    /// `ask_user` prompt for `session_id`.
    pub fn cancel_active_turn(&self, session_id: &str) -> bool {
        let asks_cancelled = self.cancel_session_asks(session_id) > 0;
        let ctrl = {
            let map = self.session_turns.lock().unwrap_or_else(|e| e.into_inner());
            map.get(session_id).cloned()
        };
        let Some(ctrl) = ctrl else {
            return asks_cancelled;
        };
        let turn_cancelled = ctrl.signal_cancel();
        let action_stopped = ctrl.stop_approved_actions();
        asks_cancelled || turn_cancelled || action_stopped
    }

    /// Delete a chat with the records of its subagents, and end what still works for it: its
    /// running turn and its subagents.
    pub async fn delete_session(&self, session_id: &str) -> Result<bool> {
        let turn_lock = Arc::clone(&self.session_turn_control(session_id).turn_lock);
        self.cancel_active_turn(session_id);
        // While this lock is held, no turn of the chat can start another subagent.
        let turn_ended = tokio::time::timeout(Duration::from_secs(3), turn_lock.lock_owned()).await;
        if turn_ended.is_err() {
            tracing::warn!("the turn of the deleted chat {session_id} has not ended yet");
        }
        let killed = self.subagents.kill_all_for_session(session_id, None).await;
        for error in killed.into_iter().filter_map(Result::err) {
            tracing::warn!("a subagent of the deleted chat {session_id} may still run: {error}");
        }
        let deleted = self.sessions.delete_session(session_id).await?;
        self.clear_goal(session_id);
        self.subagents.forget_deleted_chats().await;
        Ok(deleted)
    }

    /// Return the list of session IDs that currently have an active turn or an approved action
    /// running in memory.
    pub fn active_session_ids(&self) -> Vec<String> {
        let map = self.session_turns.lock().unwrap_or_else(|e| e.into_inner());
        let mut active = Vec::new();
        for (sid, ctrl) in map.iter() {
            let is_active = ctrl
                .active_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some();
            if is_active || !ctrl.approved_actions().is_empty() {
                active.push(sid.clone());
            }
        }
        active.sort();
        active
    }

    pub(crate) fn update_active_turn_telemetry(
        &self,
        session_id: &str,
        snapshot: ActiveTurnTelemetry,
    ) {
        let ctrl = {
            let map = self.session_turns.lock().unwrap_or_else(|e| e.into_inner());
            map.get(session_id).cloned()
        };
        if let Some(c) = ctrl {
            let seq = c
                .active_cancel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|(s, _)| *s)
                .unwrap_or(0);
            c.update_telemetry(seq, snapshot);
        }
    }

    /// Snapshot live in-flight turn telemetry for `session_id`, if a turn is currently running.
    pub(crate) fn active_turn_telemetry(&self, session_id: &str) -> Option<ActiveTurnTelemetry> {
        let ctrl = {
            let map = self.session_turns.lock().unwrap_or_else(|e| e.into_inner());
            map.get(session_id).cloned()
        };
        ctrl.and_then(|c| c.snapshot_telemetry())
    }

    pub(crate) async fn acquire_session_turn(
        &self,
        session_id: &str,
    ) -> (
        tokio::sync::OwnedMutexGuard<()>,
        ActiveTurnGuard,
        tokio::sync::watch::Receiver<bool>,
    ) {
        let ctrl = self.session_turn_control(session_id);
        // Cancel any in-flight turn + blocked `ask_user` on this session first so it unwinds
        // promptly instead of holding the session lock or interleaving messages.
        self.cancel_session_asks(session_id);
        let _ = ctrl.signal_cancel();
        let lock_guard = Arc::clone(&ctrl.turn_lock).lock_owned().await;
        let seq = self
            .turn_seq_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        {
            let mut active = ctrl.active_cancel.lock().unwrap_or_else(|e| e.into_inner());
            *active = Some((seq, cancel_tx));
        }
        ctrl.added.open();
        (lock_guard, ActiveTurnGuard { ctrl, seq }, cancel_rx)
    }

    pub async fn wait_ask_user(
        &self,
        question: String,
        options: Vec<String>,
        multi_select: bool,
        timeout: Duration,
        stream_tx: &UnboundedSender<StreamEvent>,
    ) -> EffectOutcome {
        self.wait_ask_user_for_session(None, question, options, multi_select, timeout, stream_tx)
            .await
    }

    pub async fn wait_ask_user_for_session(
        &self,
        session_id: Option<String>,
        question: String,
        options: Vec<String>,
        multi_select: bool,
        timeout: Duration,
        stream_tx: &UnboundedSender<StreamEvent>,
    ) -> EffectOutcome {
        let id = Uuid::new_v4().to_string();
        let (resp_tx, resp_rx) = oneshot::channel::<AskUserResponse>();
        self.pending_asks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id.clone(),
                PendingAskEntry {
                    session_id,
                    sender: resp_tx,
                },
            );
        // RAII guard ensures `id` is removed from `pending_asks` even if this future is dropped/cancelled.
        let _guard = PendingAskGuard {
            id: id.clone(),
            pending: Arc::clone(&self.pending_asks),
        };
        let _ = stream_tx.send(StreamEvent::AskUser {
            id: id.clone(),
            question: question.clone(),
            options,
            multi_select,
        });
        match tokio::time::timeout(timeout, resp_rx).await {
            Ok(Ok(resp)) => {
                let mut parts = Vec::new();
                let clean_answer = self.scrub(resp.answer.trim());
                if !clean_answer.trim().is_empty() {
                    parts.push(clean_answer.trim().to_string());
                }
                if !resp.selected.is_empty() {
                    let scrubbed_selected: Vec<String> =
                        resp.selected.iter().map(|s| self.scrub(s)).collect();
                    let sel = scrubbed_selected.join(", ");
                    if parts.is_empty() || parts[0] != sel {
                        parts.push(format!("selected: [{sel}]"));
                    }
                }
                let reply = if parts.is_empty() {
                    "(empty answer)".to_string()
                } else {
                    parts.join(" | ")
                };
                let scrubbed_out = self.scrub(&format!("User answered '{question}': {reply}"));
                EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output: scrubbed_out,
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
            Ok(Err(_)) => EffectOutcome {
                ok: false,
                status: "cancelled".to_string(),
                output: "ask_user cancelled before user replied.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(_) => EffectOutcome {
                ok: false,
                status: "timeout".to_string(),
                output: "ask_user timed out waiting for user response.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub fn scopes(&self) -> ScopesFile {
        ScopesFile::load_or_default(&self.data_dir_path())
    }

    /// Like `scopes()`, but fails closed when `scopes.toml` is invalid.
    pub(crate) fn checked_scopes(&self) -> Result<ScopesFile> {
        let file = self.scopes();
        file.ensure_valid()?;
        Ok(file)
    }

    pub(crate) fn resolve_scope_sync(
        &self,
        scope_id: Option<&str>,
    ) -> Result<Option<ScopeDefinition>> {
        let file = self.checked_scopes()?;
        let explicit = scope_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        if let Some(name) = explicit {
            if name == "default" {
                return Ok(file.get("default").cloned());
            }
            let def = file
                .get(&name)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("unknown scope: {}", name))?;
            return Ok(Some(def));
        }
        match self.live_scope.try_read() {
            Ok(guard) => {
                if let Some(ref live_name) = *guard {
                    let norm = live_name.trim().to_ascii_lowercase();
                    if !norm.is_empty() {
                        return Ok(file.get(&norm).cloned());
                    }
                }
                Ok(file.get("default").cloned())
            }
            Err(_) => anyhow::bail!("scope state is currently being updated; retry request"),
        }
    }

    /// The scope to check a turn's paths against. With no scope chosen, that is the folders
    /// the `default` scope blocks, such as client ledgers and SSH keys.
    ///
    /// Use this only for checks. A turn without a scope keeps its own memory bank, tools and
    /// name, which `resolve_scope` reports.
    pub(crate) fn path_rules<'a>(
        &self,
        scope: Option<&'a ScopeDefinition>,
    ) -> Result<Option<Cow<'a, ScopeDefinition>>> {
        if let Some(scope) = scope {
            return Ok(Some(Cow::Borrowed(scope)));
        }
        let default = self.checked_scopes()?.get("default").cloned();
        Ok(default
            .and_then(ScopeDefinition::blocked_folders_only)
            .map(Cow::Owned))
    }

    pub(crate) fn check_path(&self, scope: Option<&ScopeDefinition>, path: &Path) -> Result<()> {
        enforce_scope_path_for_def(self.path_rules(scope)?.as_deref(), path)
    }

    /// Enforce the active scope's `allowed_roots` and `denied_subpaths` for `path`.
    pub fn enforce_scope_path(&self, scope_id: Option<&str>, path: &Path) -> Result<()> {
        let scope = self.resolve_scope_sync(scope_id)?;
        enforce_scope_path_for_def(scope.as_ref(), path)
    }

    /// Enforce the active scope's `enabled_plugins` allow-list for `plugin_name`.
    pub fn enforce_scope_plugin(&self, scope_id: Option<&str>, plugin_name: &str) -> Result<()> {
        let scope = self.resolve_scope_sync(scope_id)?;
        enforce_scope_plugin_for_def(scope.as_ref(), plugin_name)
    }

    pub async fn active_scope_name(&self, session_id: Option<&str>) -> Option<String> {
        if let Some(sid) = session_id {
            if let Ok(Some(s)) = self.sessions.get_session_scope(sid).await {
                return Some(s);
            }
        }
        self.live_scope.read().await.clone()
    }

    pub async fn resolve_scope(&self, session_id: Option<&str>) -> Result<Option<ScopeDefinition>> {
        let file = self.checked_scopes()?;
        let Some(name) = self.active_scope_name(session_id).await else {
            return Ok(None);
        };
        Ok(file.get(&name).cloned())
    }

    pub async fn set_active_scope(
        &self,
        scope: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<Option<ScopeDefinition>> {
        let cleaned = scope
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let resolved = match cleaned.as_deref() {
            None | Some("default") => None,
            Some(name) => {
                let file = self.checked_scopes()?;
                let def = file
                    .get(name)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("unknown scope: {}", name))?;
                Some(def)
            }
        };
        let stored_name = resolved.as_ref().map(|d| d.name.clone());
        *self.live_scope.write().await = stored_name.clone();
        if let Some(sid) = session_id {
            if !sid.trim().is_empty() {
                let _ = self
                    .sessions
                    .set_session_scope(sid, stored_name.as_deref())
                    .await?;
            }
        }
        Ok(resolved)
    }

    pub fn hindsight_for_scope(&self, scope: Option<&ScopeDefinition>) -> HindsightClient {
        match scope {
            Some(def) if !def.hindsight_bank.trim().is_empty() => {
                self.hindsight.with_bank(&def.hindsight_bank)
            }
            _ => self.hindsight.clone(),
        }
    }

    pub async fn list_sentinel_cases(
        &self,
        status_filter: Option<&str>,
    ) -> Result<Vec<SentinelCase>> {
        self.sessions.list_sentinel_cases(status_filter).await
    }

    /// Ingest a sentinel anomaly case with 15-min hash deduplication.
    /// HARD INVARIANT: never mutates host files or auto-applies diffs on ingest.
    pub async fn ingest_sentinel_case(
        &self,
        mut input: NewSentinelCase,
    ) -> Result<(SentinelCase, bool)> {
        if self.decision.is_enabled() {
            if let Some((verdict, decision_id)) = self.decision.triage_sentinel_case(&input).await {
                let current_sev = input
                    .severity
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("warn")
                    .to_ascii_lowercase();
                match verdict {
                    SentinelTriageVerdict::UrgentAlert => {
                        input.severity = Some("critical".to_string());
                        tracing::info!(
                            decision_id = %decision_id,
                            title = %input.title,
                            "sentinel triage escalated case severity to critical"
                        );
                    }
                    SentinelTriageVerdict::IgnoreNoise if current_sev != "critical" => {
                        input.severity = Some("info".to_string());
                        tracing::info!(
                            decision_id = %decision_id,
                            title = %input.title,
                            "sentinel triage downgraded noisy case severity to info"
                        );
                    }
                    _ => {}
                }
            }
        }
        // Dismissal learning loop: auto-demote noisy rules that the owner repeatedly dismissed
        // (unless severity is explicitly critical).
        let probe_source = if input.source.trim().is_empty() {
            "code"
        } else {
            input.source.trim()
        };
        let probe_hash = input
            .issue_hash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                let basis = format!(
                    "{}|{}|{}",
                    probe_source.to_ascii_lowercase(),
                    input.title.trim(),
                    input.repo_path.as_deref().unwrap_or("")
                );
                modesty_effects::sha256_hex(basis.as_bytes())[..16].to_string()
            });
        let sev_is_critical = input
            .severity
            .as_deref()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("critical"));
        if !sev_is_critical
            && self
                .sessions
                .is_sentinel_rule_demoted(probe_source, &probe_hash)
                .await
                .unwrap_or(false)
        {
            input.severity = Some("info".to_string());
            tracing::info!(
                source = %probe_source,
                issue_hash = %probe_hash,
                "sentinel rule auto-demoted due to prior dismissals"
            );
        }
        let (case, created) = self.sessions.upsert_sentinel_case(input).await?;
        if created || case.status == "open" {
            let _ = self.sentinel_tx.send(case.clone());
        }
        Ok((case, created))
    }

    /// Resolve a sentinel case ("approved" or "dismissed").
    /// On "approved", if `diff` and `repo_path` are present, safely applies via `modesty-effects`
    /// (with backup snapshot + SHA-256 hash-chained audit record).
    pub async fn resolve_sentinel_case(&self, id: &str, action: &str) -> Result<SentinelCase> {
        let norm = action.trim().to_ascii_lowercase();
        if norm != "approved" && norm != "dismissed" {
            anyhow::bail!("invalid sentinel action '{action}': expected 'approved' or 'dismissed'");
        }
        let existing = self
            .sessions
            .get_sentinel_case(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("sentinel case not found: {}", id))?;
        let note = if norm == "approved" {
            match (
                existing
                    .repo_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                existing
                    .diff
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            ) {
                (Some(repo_dir), Some(diff)) => {
                    let req = EffectRequest::ApplyVerifiedDiff {
                        repo_dir: repo_dir.to_string(),
                        diff: diff.to_string(),
                        verified_badge: true,
                    };
                    let outcome = self
                        .effects
                        .execute(
                            &format!("sentinel-{}", existing.id),
                            &req,
                            "sentinel_approved",
                            None,
                        )
                        .await;
                    if !outcome.ok {
                        anyhow::bail!("failed to apply sentinel diff: {}", outcome.output);
                    }
                    outcome.output
                }
                _ => {
                    self.effects.record_custom_audit(
                        &format!("sentinel-{}", existing.id),
                        "sentinel_approve",
                        &format!(
                            "Approved sentinel case '{}' (no diff attached)",
                            existing.title
                        ),
                        "sentinel_approved",
                        true,
                        "approved without disk mutation",
                    );
                    "Approved (no diff attached)".to_string()
                }
            }
        } else {
            self.effects.record_custom_audit(
                &format!("sentinel-{}", existing.id),
                "sentinel_dismiss",
                &format!("Dismissed sentinel case '{}'", existing.title),
                "sentinel_dismissed",
                true,
                "dismissed by user",
            );
            "Dismissed by user".to_string()
        };

        let updated = self
            .sessions
            .update_sentinel_case_status(id, &norm, Some(&note))
            .await?
            .ok_or_else(|| anyhow::anyhow!("sentinel case not found: {}", id))?;
        let _ = self
            .sessions
            .record_sentinel_feedback(&updated.source, &updated.issue_hash, norm == "approved")
            .await;
        let _ = self.sentinel_tx.send(updated.clone());
        Ok(updated)
    }

    /// Zero-LLM deterministic sync of open loops from live runtime state:
    /// aging pending approvals, parked/blocked durable jobs, stalled session plans,
    /// and automatic staleness expiration.
    pub async fn sync_deterministic_open_loops(&self) -> Result<(usize, usize)> {
        if !self.config.extension_controls.proactivity_enabled {
            return Ok((0, 0));
        }
        let now = Utc::now();
        let owner = self.owner_first_name();
        let mut upserted = 0usize;

        // 1. Aging pending approvals (> 15 min old).
        let pending = self.effects.list_pending();
        let mut active_approval_keys = Vec::new();
        for p in &pending {
            let age_mins = chrono::DateTime::parse_from_rfc3339(&p.created_at)
                .map(|dt| (now - dt.with_timezone(&Utc)).num_minutes())
                .unwrap_or(0);
            if age_mins >= 15 {
                let dk = format!("approval:{}", p.id);
                active_approval_keys.push(dk.clone());
                let scope = self
                    .sessions
                    .get_session_scope(&p.session_id)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "default".to_string());
                let (_, created) = self
                    .sessions
                    .upsert_open_loop(crate::store::NewOpenLoop {
                        dedupe_key: Some(dk),
                        owner: owner.clone(),
                        scope: Some(scope),
                        kind: "stale_approval".to_string(),
                        title: format!("Pending approval ({}m): {}", age_mins, p.summary),
                        detail: format!(
                            "Approval {} (risk={:?}) waiting in session {}",
                            p.id, p.risk, p.session_id
                        ),
                        source_session_id: Some(p.session_id.clone()),
                        priority: Some("high".to_string()),
                        due_at: None,
                        stale_after: Some((now + chrono::Duration::days(7)).to_rfc3339()),
                    })
                    .await?;
                if created {
                    upserted += 1;
                }
            }
        }
        let mut resolved = self
            .sessions
            .resolve_cleared_loops_for_kind("stale_approval", &active_approval_keys)
            .await
            .unwrap_or(0);

        // 2. Parked / attention-needing durable jobs.
        let mut active_job_keys = Vec::new();
        if let Ok(all_jobs) = crate::jobs::list_jobs(&self.jobs) {
            for j in all_jobs {
                let needs_human = matches!(
                    j.status,
                    crate::jobs::JobStatus::AwaitingApproval
                        | crate::jobs::JobStatus::Blocked
                        | crate::jobs::JobStatus::BudgetParked
                        | crate::jobs::JobStatus::NeedsAttention
                        | crate::jobs::JobStatus::Failed
                );
                if needs_human {
                    let dk = format!("job:{}", j.job_id);
                    active_job_keys.push(dk.clone());
                    let scope = if j.plan.scope.trim().is_empty() {
                        "default".to_string()
                    } else {
                        j.plan.scope.clone()
                    };
                    let (_, created) = self
                        .sessions
                        .upsert_open_loop(crate::store::NewOpenLoop {
                            dedupe_key: Some(dk),
                            owner: owner.clone(),
                            scope: Some(scope),
                            kind: "blocked_job".to_string(),
                            title: format!("Job {:?}: {}", j.status, j.plan.goal),
                            detail: format!(
                                "Durable job {} is {:?} (steps_done={}, loop_passes={})",
                                j.job_id, j.status, j.steps_done, j.loop_passes_used
                            ),
                            source_session_id: None,
                            priority: Some("high".to_string()),
                            due_at: None,
                            stale_after: Some((now + chrono::Duration::days(14)).to_rfc3339()),
                        })
                        .await?;
                    if created {
                        upserted += 1;
                    }
                }
            }
        }
        resolved += self
            .sessions
            .resolve_cleared_loops_for_kind("blocked_job", &active_job_keys)
            .await
            .unwrap_or(0);

        // 3. Stalled session plans untouched > 24h while still drafting or executing.
        let mut active_plan_keys = Vec::new();
        let plans_dir = self.data_dir_path().join("plans");
        if let Ok(entries) = std::fs::read_dir(&plans_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Ok(raw) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(plan) = serde_json::from_str::<crate::events::PlanState>(&raw) else {
                    continue;
                };
                if !matches!(plan.mode.as_str(), "drafting" | "executing") {
                    continue;
                }
                let age_hours = chrono::DateTime::parse_from_rfc3339(&plan.updated_at)
                    .map(|dt| (now - dt.with_timezone(&Utc)).num_hours())
                    .unwrap_or(0);
                if age_hours >= 24 {
                    let sid = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let dk = format!("plan:{sid}");
                    active_plan_keys.push(dk.clone());
                    let scope = self
                        .sessions
                        .get_session_scope(&sid)
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| "default".to_string());
                    let (_, created) = self
                        .sessions
                        .upsert_open_loop(crate::store::NewOpenLoop {
                            dedupe_key: Some(dk),
                            owner: owner.clone(),
                            scope: Some(scope),
                            kind: "stalled_plan".to_string(),
                            title: format!("Stalled plan ({}h): {}", age_hours, plan.task),
                            detail: format!(
                                "Session {sid} plan is still '{}' ({} step(s)).",
                                plan.mode,
                                plan.steps.len()
                            ),
                            source_session_id: Some(sid),
                            priority: Some("normal".to_string()),
                            due_at: None,
                            stale_after: Some((now + chrono::Duration::days(14)).to_rfc3339()),
                        })
                        .await?;
                    if created {
                        upserted += 1;
                    }
                }
            }
        }
        resolved += self
            .sessions
            .resolve_cleared_loops_for_kind("stalled_plan", &active_plan_keys)
            .await
            .unwrap_or(0);

        resolved += self.sessions.expire_stale_open_loops().await.unwrap_or(0);
        Ok((upserted, resolved))
    }

    pub async fn active_model(&self) -> String {
        self.live_model.read().await.clone()
    }

    pub async fn set_model(&self, model: &str) {
        let trimmed = model.trim();
        if !trimmed.is_empty() {
            self.forget_found_model().await;
            *self.live_model.write().await = trimmed.to_string();
        }
    }

    pub fn active_base_url(&self) -> String {
        self.basalt.base_url()
    }

    /// Reload the active `BasaltClient` endpoint URL and optionally update the active model
    /// at runtime without restarting `ModestyRuntime`.
    pub async fn reload_basalt_endpoint(&self, base_url: &str, model: Option<&str>) {
        let trimmed_url = base_url.trim();
        if !trimmed_url.is_empty() {
            self.basalt.set_base_url(trimmed_url);
        }
        if let Some(m) = model {
            self.set_model(m).await;
        }
    }

    /// Sends this key to the model on this computer from now on, also after the vault was read
    /// again, and keeps it out of everything that is shown.
    pub(crate) fn use_local_model_key(&self, key: &str) {
        *self.live_api_key.write().unwrap_or_else(|e| e.into_inner()) =
            Some(crate::engine_supervisor::LOCAL_MODEL_KEY_HANDLE.to_string());
        self.redactor
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .add_literal(key);
        self.basalt.set_local_api_key(Some(key.to_string()));
    }

    pub async fn active_thinking_level(&self) -> ThinkingLevel {
        *self.live_thinking_level.read().await
    }

    pub async fn set_thinking_level(&self, level: ThinkingLevel) {
        *self.live_thinking_level.write().await = level;
    }

    pub async fn active_harness_mode(&self) -> HarnessMode {
        *self.live_harness_mode.read().await
    }

    pub async fn set_harness_mode(&self, mode: HarnessMode) {
        *self.live_harness_mode.write().await = mode;
    }

    pub async fn is_minimal_harness_for(&self, profile: &tool_adapt::ModelProfile) -> bool {
        self.active_harness_mode().await.is_minimal_for(profile)
    }

    pub async fn is_lean_cold_start_for(&self, profile: &tool_adapt::ModelProfile) -> bool {
        self.active_harness_mode()
            .await
            .uses_lean_cold_start(profile)
    }

    #[cfg(test)]
    pub(crate) fn invalidate_session_prompt_cache(&self, session_id: &str) {
        self.session_prompt_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id);
    }

    #[cfg(test)]
    pub(crate) fn invalidate_all_session_prompt_caches(&self) {
        self.session_prompt_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Clear only the latched situational tool-surface flags for a session so `/plan` and
    /// `/goal` transitions expose/hide their tools without wiping frozen system prompt or pinned
    /// KV prefix stamps and tail notes.
    pub(crate) fn clear_session_tool_flags(&self, session_id: &str) {
        if let Some(entry) = self
            .session_prompt_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(session_id)
        {
            entry.frozen_tool_flags = None;
        }
    }

    pub(crate) fn model_favorites_path(&self) -> PathBuf {
        ModestyConfig::expand_path(&self.config.data_dir).join("model_favorites.json")
    }

    pub fn favorite_models(&self) -> Vec<String> {
        let path = self.model_favorites_path();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<String>>(&raw)
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    pub fn save_favorite_models(&self, favs: &[String]) -> Result<Vec<String>> {
        let mut dedup: Vec<String> = Vec::new();
        for f in favs {
            let t = f.trim();
            if !t.is_empty() && !dedup.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                dedup.push(t.to_string());
            }
        }
        let path = self.model_favorites_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension(format!("json.tmp.{}", Uuid::new_v4()));
        std::fs::write(&tmp, serde_json::to_string_pretty(&dedup)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(dedup)
    }

    pub fn toggle_favorite_model(
        &self,
        model_id: &str,
        force_state: Option<bool>,
    ) -> Result<(bool, Vec<String>)> {
        let target = model_id.trim();
        if target.is_empty() {
            anyhow::bail!("model id cannot be empty");
        }
        let mut favs = self.favorite_models();
        let existing_idx = favs.iter().position(|x| x.eq_ignore_ascii_case(target));
        let now_fav = match force_state {
            Some(true) => {
                if existing_idx.is_none() {
                    favs.insert(0, target.to_string());
                }
                true
            }
            Some(false) => {
                if let Some(idx) = existing_idx {
                    favs.remove(idx);
                }
                false
            }
            None => {
                if let Some(idx) = existing_idx {
                    favs.remove(idx);
                    false
                } else {
                    favs.insert(0, target.to_string());
                    true
                }
            }
        };
        let saved = self.save_favorite_models(&favs)?;
        Ok((now_fav, saved))
    }

    pub async fn list_models(&self) -> Vec<ModelInfo> {
        let cur = self.active_model().await;
        let models = self.basalt.fetch_models(&cur).await;
        self.curate_models(models)
    }

    /// [`Self::list_models`] for clients that poll: never waits long for an engine that does
    /// not answer.
    pub async fn latest_models(&self) -> Vec<ModelInfo> {
        let cur = self.active_model().await;
        let models = self.basalt.latest_models(&cur).await;
        self.curate_models(models)
    }

    fn curate_models(&self, mut models: Vec<ModelInfo>) -> Vec<ModelInfo> {
        models.retain(|m| !self.config.is_model_hidden(&m.id));
        // Ensure any starred favorite model is always present in the list
        for fav in self.favorite_models() {
            if self.config.is_model_hidden(&fav) {
                continue;
            }
            if !models.iter().any(|m| m.id.eq_ignore_ascii_case(&fav)) {
                let lower = fav.to_ascii_lowercase();
                let (provider, owned_by, note) = if lower.starts_with("nous/") {
                    ("nous", "nous", "★ Favorite · Nous Portal")
                } else if lower.starts_with("openrouter/") {
                    ("openrouter", "openrouter", "★ Favorite · OpenRouter")
                } else if lower.starts_with("gemini/") {
                    ("gemini", "gemini", "★ Favorite · Google Gemini")
                } else {
                    ("local", "basalt", "★ Favorite · Local GPU")
                };
                models.push(ModelInfo {
                    id: fav,
                    owned_by: owned_by.to_string(),
                    max_model_len: None,
                    loaded: true,
                    provider: Some(provider.to_string()),
                    note: Some(note.to_string()),
                });
            }
        }
        models
    }

    pub async fn list_catalog_models(&self, query: Option<&str>) -> Vec<ModelInfo> {
        let cur = self.active_model().await;
        let mut models = self.basalt.fetch_catalog_models(&cur, query).await;
        models.retain(|m| !self.config.is_model_hidden(&m.id));
        if query.map(str::trim).unwrap_or("").is_empty() {
            for fav in self.favorite_models() {
                if self.config.is_model_hidden(&fav) {
                    continue;
                }
                if !models.iter().any(|m| m.id.eq_ignore_ascii_case(&fav)) {
                    let lower = fav.to_ascii_lowercase();
                    let provider = if lower.starts_with("nous/") {
                        "nous"
                    } else if lower.starts_with("openrouter/") {
                        "openrouter"
                    } else if lower.starts_with("gemini/") {
                        "gemini"
                    } else {
                        "local"
                    };
                    models.push(ModelInfo {
                        id: fav,
                        owned_by: provider.to_string(),
                        max_model_len: None,
                        loaded: true,
                        provider: Some(provider.to_string()),
                        note: Some("★ Favorite".to_string()),
                    });
                }
            }
        }
        models
    }

    pub fn scrub(&self, text: &str) -> String {
        self.redactor
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .scrub(text)
    }

    pub async fn sync_redactor(&self) {
        let (fresh, search_keys, router_keys) = {
            let v = self.vault.read().await;
            (
                v.redactor(),
                extract_search_keys_from_vault(&v),
                extract_router_keys_from_vault(&v),
            )
        };
        if let Ok(mut guard) = self.redactor.write() {
            // Merge rather than replace so secrets rotated out of vault.enc (e.g. previous
            // OAuth access/refresh tokens) remain redacted in error strings and logs.
            guard.merge_from(&fresh);
            // MOD-50 section 5: keep env-resolved router keys registered with the redactor.
            for k in [
                router_keys.gemini.as_deref(),
                router_keys.openrouter.as_deref(),
                router_keys.nous.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                guard.add_literal(k);
            }
            guard.load_host_private_literals(&self.data_dir_path());
        }
        self.effects.set_search_keys(search_keys);
        self.basalt.set_router_keys(router_keys);
        let mtime = std::fs::metadata(self.data_dir_path().join("vault.enc"))
            .ok()
            .and_then(|m| m.modified().ok());
        *self.vault_mtime.lock().await = mtime;
    }

    pub fn data_dir_path(&self) -> PathBuf {
        ModestyConfig::expand_path(&self.config.data_dir)
    }

    pub async fn create_session(&self) -> String {
        self.create_session_with_origin(None).await
    }

    pub async fn create_session_with_origin(&self, origin: Option<&str>) -> String {
        self.sessions
            .create_session_with_origin("New session", origin)
            .await
            .unwrap_or_else(|_| Uuid::new_v4().to_string())
    }

    pub(crate) fn vault_uses_passphrase_mode(
        &self,
        vault_path: &Path,
        current_vault_debug: &str,
    ) -> bool {
        if current_vault_debug.contains("kdf: \"argon2id\"")
            || current_vault_debug.contains("kdf: \"memory\"")
        {
            return true;
        }
        if let Ok(raw) = std::fs::read_to_string(vault_path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(kdf) = v.get("kdf").and_then(|k| k.as_str()) {
                    return kdf != "keyfile";
                }
            }
        }
        false
    }

    pub async fn reload_vault_from_disk(&self) {
        let dir = ModestyConfig::expand_path(&self.config.data_dir);
        let vault_path = dir.join("vault.enc");
        let current_mtime = std::fs::metadata(&vault_path)
            .ok()
            .and_then(|m| m.modified().ok());
        {
            let cached = self.vault_mtime.lock().await;
            if current_mtime.is_some() && *cached == current_mtime {
                return;
            }
        }
        // Preserve passphrase-unlocked mode instead of attempting to reopen with `master.key`
        // (which would create a spurious keyfile or fail/clobber an unlocked passphrase vault).
        let current_debug = {
            let guard = self.vault.read().await;
            format!("{:?}", *guard)
        };
        let stored_pw = self
            .vault_passphrase
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
            .or_else(|| {
                std::env::var("MODESTY_VAULT_PASSPHRASE")
                    .ok()
                    .filter(|s| !s.is_empty())
            });
        let is_passphrase_mode =
            stored_pw.is_some() || self.vault_uses_passphrase_mode(&vault_path, &current_debug);
        if is_passphrase_mode && stored_pw.is_none() {
            // Unlocked via passphrase without retained passphrase: keep current in-memory vault intact.
            *self.vault_mtime.lock().await = current_mtime;
            return;
        }

        let reopened = if let Some(ref pw) = stored_pw {
            SecretVault::open_or_create_auto(&dir, Some(pw.as_str()))
        } else {
            SecretVault::open_or_create_auto(&dir, None)
        };

        if let Ok(fresh) = reopened {
            let mut fresh_redactor = fresh.redactor();
            let search_keys = extract_search_keys_from_vault(&fresh);
            let router_keys = extract_router_keys_from_vault(&fresh);
            let api_key = self
                .live_api_key
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let resolved_local_api_key = api_key.as_deref().and_then(|raw| {
                if raw.trim().starts_with("secret://") {
                    resolve_secret_handle(&fresh, raw)
                } else {
                    Some(raw.trim().to_string()).filter(|s| !s.is_empty())
                }
            });
            for k in [
                router_keys.gemini.as_deref(),
                router_keys.openrouter.as_deref(),
                router_keys.nous.as_deref(),
                resolved_local_api_key.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                fresh_redactor.add_literal(k);
            }
            fresh_redactor.load_host_private_literals(&dir);
            {
                let mut guard = self.vault.write().await;
                *guard = fresh;
            }
            {
                let mut rg = self.redactor.write().unwrap_or_else(|e| e.into_inner());
                *rg = fresh_redactor;
            }
            self.effects.set_search_keys(search_keys);
            self.basalt.set_local_api_key(resolved_local_api_key);
            self.basalt.set_router_keys(router_keys);
            *self.vault_mtime.lock().await = current_mtime;
        }
    }

    pub fn plugins_dir(&self) -> PathBuf {
        ModestyConfig::expand_path(&self.config.data_dir).join("plugins")
    }

    pub fn connectors_scripts_dir(&self) -> PathBuf {
        if let Ok(repo) = std::env::var("MODESTY_REPO_DIR") {
            let candidate = PathBuf::from(repo).join("scripts").join("connectors");
            if candidate.is_dir() {
                return candidate;
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            for ancestor in exe.ancestors().skip(1).take(4) {
                let candidate = ancestor.join("scripts").join("connectors");
                if candidate.is_dir() {
                    return candidate;
                }
            }
        }
        dirs::home_dir()
            .map(|h| h.join("modesty").join("scripts").join("connectors"))
            .unwrap_or_else(|| PathBuf::from("scripts/connectors"))
    }

    /// Upsert a plugin manifest in memory and immediately connect (or disconnect if disabled)
    /// without holding `plugins` or `vault` locks across MCP handshakes.
    pub async fn upsert_and_connect_plugin(
        &self,
        manifest: modesty_plugins::PluginManifest,
    ) -> Result<usize, String> {
        let name = manifest.name.clone();
        let enabled = manifest.enabled;
        let old_client = {
            let mut reg = self.plugins.lock().await;
            let old = reg.disconnect_plugin(&name);
            reg.register_manifest(manifest.clone());
            if !enabled {
                reg.clear_error(&name);
            }
            old
        };
        if let Some(c) = old_client {
            c.lock().await.shutdown().await;
        }
        if !enabled {
            return Ok(0);
        }
        if let Err(err) = self.config.plugin_policy.check_manifest(
            &manifest.name,
            manifest.transport == modesty_plugins::PluginTransport::Stdio,
        ) {
            let mut reg = self.plugins.lock().await;
            reg.record_error(&name, &err);
            return Err(err);
        }

        self.reload_vault_from_disk().await;
        let prepared = {
            let vault_guard = self.vault.read().await;
            PluginRegistry::prepare_manifest_env_or_headers(&manifest, &vault_guard)
        };
        let (m, resolved) = match prepared {
            Ok(pair) => pair,
            Err(err) => {
                let mut reg = self.plugins.lock().await;
                reg.record_error(&name, &err);
                return Err(err);
            }
        };

        let (_, res) = PluginRegistry::connect_prepared(m, resolved).await;
        match res {
            Ok((client, tools)) => {
                let mut reg = self.plugins.lock().await;
                let count = reg.register_connected(name, client, tools);
                Ok(count)
            }
            Err(err) => {
                let mut reg = self.plugins.lock().await;
                reg.record_error(&name, &err);
                Err(err)
            }
        }
    }

    /// Disconnect (and optionally remove) a plugin cleanly, dropping the registry lock
    /// before shutting down the child process.
    pub async fn disconnect_plugin_live(&self, name: &str, remove_manifest: bool) -> bool {
        let old_client = {
            let mut reg = self.plugins.lock().await;
            if remove_manifest {
                reg.remove_plugin(name)
            } else {
                reg.clear_error(name);
                reg.disconnect_plugin(name)
            }
        };
        if let Some(c) = old_client {
            c.lock().await.shutdown().await;
            true
        } else {
            false
        }
    }

    /// Test a plugin manifest (handshake + tools/list) without mutating the live registry.
    pub async fn test_plugin_manifest(
        &self,
        manifest: &modesty_plugins::PluginManifest,
    ) -> Result<Vec<modesty_plugins::PluginToolDef>, String> {
        self.config.plugin_policy.check_manifest(
            &manifest.name,
            manifest.transport == modesty_plugins::PluginTransport::Stdio,
        )?;
        self.reload_vault_from_disk().await;
        let (m, resolved) = {
            let vault_guard = self.vault.read().await;
            PluginRegistry::prepare_manifest_env_or_headers(manifest, &vault_guard)?
        };
        PluginRegistry::test_manifest_connection(&m, &resolved).await
    }

    /// Reload all manifests from `<data_dir>/plugins` and reconnect enabled plugins concurrently.
    pub async fn reload_all_plugins_from_disk(&self) -> Vec<(String, Result<usize, String>)> {
        let plugins_dir = self.plugins_dir();
        let manifests = PluginRegistry::load_manifests_from_dir(&plugins_dir).unwrap_or_default();

        // Detach existing clients so we can shut them down outside the lock.
        let old_clients = {
            let mut reg = self.plugins.lock().await;
            let names: Vec<String> = reg.list_manifests().into_iter().map(|m| m.name).collect();
            let mut detached = Vec::new();
            for n in names {
                if let Some(c) = reg.remove_plugin(&n) {
                    detached.push(c);
                }
            }
            reg.replace_manifests(manifests);
            detached
        };
        for c in old_clients {
            c.lock().await.shutdown().await;
        }

        self.reload_vault_from_disk().await;
        let (ready_raw, mut results) = {
            let reg = self.plugins.lock().await;
            let vault_guard = self.vault.read().await;
            reg.prepare_enabled_connections(&vault_guard)
        };
        let mut ready = Vec::with_capacity(ready_raw.len());
        for (m, resolved) in ready_raw {
            if let Err(err) = self.config.plugin_policy.check_manifest(
                &m.name,
                m.transport == modesty_plugins::PluginTransport::Stdio,
            ) {
                results.push((m.name, Err(err)));
            } else {
                ready.push((m, resolved));
            }
        }
        {
            let mut reg = self.plugins.lock().await;
            for (name, res) in &results {
                if let Err(err) = res {
                    if err != "disabled" {
                        reg.record_error(name, err);
                    }
                }
            }
        }
        let mut join_set = tokio::task::JoinSet::new();
        for (m, resolved) in ready {
            join_set.spawn(PluginRegistry::connect_prepared(m, resolved));
        }
        while let Some(joined) = join_set.join_next().await {
            if let Ok((name, res)) = joined {
                let mut reg = self.plugins.lock().await;
                match res {
                    Ok((client, tools)) => {
                        let count = reg.register_connected(name.clone(), client, tools);
                        results.push((name, Ok(count)));
                    }
                    Err(err) => {
                        reg.record_error(&name, &err);
                        results.push((name, Err(err)));
                    }
                }
            }
        }
        results
    }
}

pub(crate) fn extract_file_attach_path(tc: &ToolCall) -> Option<(String, Option<String>)> {
    let args: serde_json::Value = serde_json::from_str(&tc.arguments).ok()?;
    let path = args.get("path").and_then(|v| v.as_str())?.to_string();
    if path.is_empty() {
        return None;
    }
    let label = args
        .get("label")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    Some((path, label))
}

#[cfg(test)]
mod text_arg_tests {
    use super::*;

    fn effect(name: &str, args: Value) -> EffectRequest {
        let tc = ToolCall {
            id: "1".into(),
            name: name.into(),
            arguments: args.to_string(),
            extra_content: None,
        };
        tool_call_to_effect_with_cwd("/w", &tc)
    }

    #[test]
    fn a_number_sent_as_file_content_is_written() {
        for (sent, kept) in [
            (json!(1555), "1555"),
            (json!(true), "true"),
            (json!("1555\n"), "1555\n"),
            (json!(""), ""),
            (json!({"a": 1}), "{\n  \"a\": 1\n}"),
        ] {
            match effect("write_file", json!({"path": "t.txt", "content": sent})) {
                EffectRequest::WriteFile { content, .. } => assert_eq!(content, kept),
                other => panic!("unexpected effect {other:?}"),
            }
        }
    }

    #[test]
    fn numbers_in_an_edit_are_kept() {
        let args = json!({"path": "t.txt", "old_str": 12, "new_str": 15});
        match effect("edit_file", args) {
            EffectRequest::EditFile {
                old_str, new_str, ..
            } => {
                assert_eq!((old_str.as_str(), new_str.as_str()), ("12", "15"));
            }
            other => panic!("unexpected effect {other:?}"),
        }
    }
}
