//! Tool dispatch handlers for the Modesty runtime.
//!
//! The module is split by tool domain so each file stays small and focused:
//! - [`helpers`]: argument extraction, outcome/JSON formatting, shared utilities
//! - [`memory`]: fast-dispatch memory, session, plan, goal, and loop tools
//! - [`subagents`]: subagent lifecycle tool
//! - [`jobs_bg`]: durable jobs and background task tools
//! - [`sites_peers`]: Tailscale hosted sites and peer messaging tools

mod helpers;
mod jobs_bg;
mod memory;
mod sites_peers;
mod subagents;

pub(crate) use subagents::SubagentCallContext;

#[cfg(test)]
use serde_json::{json, Value};

use modesty_effects::{EffectOutcome, EffectRequest};

use crate::config::ModestyConfig;
use crate::jobs;
#[cfg(test)]
use crate::llm::ToolCall;
use crate::scopes::ScopeDefinition;
use crate::tools_builtin::ToolExecutionContext;

use super::ModestyRuntime;

impl ModestyRuntime {
    fn tool_exec_ctx<'a>(
        &'a self,
        session_id: &'a str,
        session_title: Option<&'a str>,
        scope: Option<&'a ScopeDefinition>,
    ) -> ToolExecutionContext<'a> {
        ToolExecutionContext {
            session_id,
            session_title,
            cwd: &self.config.cwd,
            data_dir: self.data_dir_path(),
            scope,
            effects: &self.effects,
            plugins: &self.plugins,
            hindsight: &self.hindsight,
            hindsight_shared_bank: self.config.hindsight_shared_bank.as_deref(),
            redactor: &self.redactor,
        }
    }

    pub(crate) async fn execute_effect_with_plugins(
        &self,
        session_id: &str,
        req: &EffectRequest,
        decision_label: &str,
        scope: Option<&ScopeDefinition>,
        heartbeat_tx: Option<tokio::sync::mpsc::UnboundedSender<modesty_effects::EffectHeartbeat>>,
    ) -> EffectOutcome {
        if matches!(req, EffectRequest::SelfRebuild { .. })
            && !self.config.extension_controls.self_modify_enabled
        {
            return self.effects.record_denied(
                session_id,
                req,
                "DENIED: self-modification is disabled (config [extension_controls].self_modify_enabled = false)",
            );
        }
        if let EffectRequest::PluginTool {
            plugin, tool, args, ..
        } = req
        {
            if plugin == "tailscale_site" {
                return self
                    .execute_tailscale_site_tool(session_id, tool, args, decision_label, scope)
                    .await;
            }
        }
        let session_title = if matches!(req, EffectRequest::PluginTool { .. }) {
            self.sessions
                .get_session_title(session_id)
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        let tctx = self.tool_exec_ctx(session_id, session_title.as_deref(), scope);
        crate::tools_builtin::BuiltinToolExecutor::execute_effect_with_plugins(
            &tctx,
            req,
            decision_label,
            heartbeat_tx,
        )
        .await
    }

    pub(crate) fn live_job_pin(&self, active_model: &str) -> jobs::VersionPin {
        jobs::probe_status_pin(&self.config.base_url, env!("CARGO_PKG_VERSION")).unwrap_or_else(
            |_| {
                let model = if active_model.trim().is_empty() {
                    self.config.model.as_str()
                } else {
                    active_model
                };
                let mut pin = jobs::VersionPin::current(
                    env!("CARGO_PKG_VERSION"),
                    model,
                    "core6-18/passes3",
                    "nvfp4",
                );
                let lower = model.to_ascii_lowercase();
                if lower.starts_with("openrouter/")
                    || lower.starts_with("nous/")
                    || lower.starts_with("gemini/")
                {
                    pin.engine = "remote".to_string();
                }
                pin
            },
        )
    }

    pub(crate) fn read_kernel_token(&self) -> Option<String> {
        let p = self.config.kernel_token_file.as_deref()?;
        let expanded = ModestyConfig::expand_path(p);
        std::fs::read_to_string(expanded)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

/// Returns true if an outer tool-call batch contains mutations that could race
/// (lost-update on the same file, edit+read on the same file, or shell/diff calls
/// racing with file writes) and therefore must execute sequentially in emitted order.
#[cfg(test)]
pub(crate) fn batch_has_conflicting_mutations(
    calls: &[(ToolCall, String, Option<String>)],
) -> bool {
    batch_has_conflicting_mutations_with_cwd(".", calls)
}

#[cfg(test)]
pub(crate) fn batch_has_conflicting_mutations_with_cwd(
    default_cwd: &str,
    calls: &[(ToolCall, String, Option<String>)],
) -> bool {
    use std::path::{Path, PathBuf};

    use crate::scopes::resolve_path_for_scope;
    use crate::scopes::resolve_tool_path;
    use crate::tool_adapt;

    if calls.len() <= 1 {
        return false;
    }
    let mut write_paths: Vec<PathBuf> = Vec::new();
    let mut read_paths: Vec<PathBuf> = Vec::new();
    let mut has_any_file_write = false;
    let mut has_any_file_read = false;
    let mut global_mut_count = 0usize;

    let paths_overlap =
        |a: &Path, b: &Path| -> bool { a == b || a.starts_with(b) || b.starts_with(a) };

    for (raw_tc, _, block_msg) in calls {
        if block_msg.is_some() {
            continue;
        }
        let tc = tool_adapt::normalize_tool_call(raw_tc);
        let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
        let raw_path_opt = args
            .get("path")
            .or_else(|| args.get("file_path"))
            .or_else(|| args.get("repo_dir"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        match tc.name.as_str() {
            "edit_file" | "write_file" => {
                has_any_file_write = true;
                let Some(raw) = raw_path_opt else {
                    return true;
                };
                let norm = resolve_path_for_scope(&resolve_tool_path(default_cwd, raw));
                if write_paths.iter().any(|w| paths_overlap(w, &norm)) {
                    return true;
                }
                if read_paths.iter().any(|r| paths_overlap(r, &norm)) {
                    return true;
                }
                write_paths.push(norm);
            }
            "apply_verified_diff" | "terminal" | "self_rebuild" => {
                global_mut_count += 1;
                if global_mut_count >= 2 {
                    return true;
                }
            }
            "read_file" | "view_image" | "search_files" | "list_dir" => {
                has_any_file_read = true;
                let effective_raw = match raw_path_opt {
                    Some(r) => r,
                    None if matches!(tc.name.as_str(), "search_files" | "list_dir") => ".",
                    None => continue,
                };
                let norm = resolve_path_for_scope(&resolve_tool_path(default_cwd, effective_raw));
                if write_paths.iter().any(|w| paths_overlap(w, &norm)) {
                    return true;
                }
                read_paths.push(norm);
            }
            _ => {}
        }
    }
    global_mut_count > 0 && (has_any_file_write || has_any_file_read)
}
