//! Unified built-in tool executor shared between main agent turns (`ModestyRuntime`)
//! and subagent workers (`SubagentManager`).
//!
//! Centralizes scope enforcement, `scope_denied` audit logging, secret scrubbing,
//! private-scope audit redaction, and MCP plugin detached dispatch so main turns and
//! subagents never drift in security or audit coverage.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::Mutex;
use uuid::Uuid;

use modesty_effects::{EffectEngine, EffectOutcome, EffectRequest};
use modesty_plugins::PluginRegistry;
use modesty_secrets::SecretRedactor;

use crate::memory::{format_loaded_skill, HindsightClient, SkillRegistry};
use crate::runtime::{
    is_sys_or_proc_path, unknown_external_tool_message, ModestyRuntime, SYS_PROC_HINT,
};
use crate::scopes::{
    enforce_scope_path_for_def, enforce_scope_plugin_for_def, enforce_scope_read_path_for_def,
    resolve_tool_path, ScopeDefinition,
};
use crate::tool_adapt;

/// Execution context shared across main-turn and subagent built-in tool dispatch.
pub struct ToolExecutionContext<'a> {
    pub session_id: &'a str,
    pub session_title: Option<&'a str>,
    pub cwd: &'a str,
    pub data_dir: PathBuf,
    pub scope: Option<&'a ScopeDefinition>,
    pub effects: &'a EffectEngine,
    pub plugins: &'a Mutex<PluginRegistry>,
    pub hindsight: &'a HindsightClient,
    pub hindsight_shared_bank: Option<&'a str>,
    pub redactor: &'a Arc<std::sync::RwLock<SecretRedactor>>,
}

impl<'a> ToolExecutionContext<'a> {
    pub fn scrub(&self, text: &str) -> String {
        self.redactor
            .read()
            .map(|r| r.scrub(text))
            .unwrap_or_else(|e| e.into_inner().scrub(text))
    }

    pub fn hindsight_for_scope(&self) -> HindsightClient {
        if let Some(sc) = self.scope {
            if !sc.hindsight_bank.trim().is_empty() {
                return self.hindsight.with_bank(&sc.hindsight_bank);
            }
        }
        self.hindsight.clone()
    }
}

/// Shared audited, scrubbed, scope-enforced built-in tool executor.
pub struct BuiltinToolExecutor;

impl BuiltinToolExecutor {
    pub async fn execute_list_dir(ctx: &ToolExecutionContext<'_>, args: &Value) -> EffectOutcome {
        let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let full_path = resolve_tool_path(ctx.cwd, raw_path);
        let sys_proc = is_sys_or_proc_path(raw_path, &full_path);
        if let Err(e) = enforce_scope_path_for_def(ctx.scope, &full_path) {
            let msg = e.to_string();
            let audit_id = ctx.effects.record_custom_audit(
                ctx.session_id,
                "list_dir",
                &format!("list_dir {}", full_path.display()),
                "scope_denied",
                false,
                &msg,
            );
            let output = if sys_proc {
                format!("DENIED: {msg}. {SYS_PROC_HINT}")
            } else {
                format!("DENIED: {msg}")
            };
            return EffectOutcome {
                ok: false,
                status: "denied".to_string(),
                output,
                audit_id,
            };
        }
        let max_depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(2) as usize;
        let show_hidden = args
            .get("show_hidden")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let res = tokio::task::spawn_blocking(move || {
            tool_adapt::render_list_dir(&full_path, max_depth, show_hidden)
        })
        .await
        .unwrap_or_else(|e| Err(format!("list_dir error: {e}")));
        match res {
            Ok(out) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&out),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => {
                let mut output = ctx.scrub(&e);
                if sys_proc {
                    output = format!("{output}. {SYS_PROC_HINT}");
                }
                EffectOutcome {
                    ok: false,
                    status: "error".to_string(),
                    output,
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
        }
    }

    pub async fn execute_read_file(ctx: &ToolExecutionContext<'_>, args: &Value) -> EffectOutcome {
        let raw_path = args
            .get("path")
            .or_else(|| args.get("file_path"))
            .or_else(|| args.get("file"))
            .or_else(|| args.get("target"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if raw_path.trim().is_empty() {
            return EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: "ERROR: read_file requires a non-empty 'path' (e.g. {\"path\": \"src/main.rs\", \"offset\": 1, \"limit\": 200}).".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            };
        }
        let full_path = resolve_tool_path(ctx.cwd, raw_path);
        let sys_proc = is_sys_or_proc_path(raw_path, &full_path);
        if let Err(e) = enforce_scope_read_path_for_def(ctx.scope, &ctx.data_dir, &full_path) {
            let msg = e.to_string();
            let audit_id = ctx.effects.record_custom_audit(
                ctx.session_id,
                "read_file",
                &format!("read_file {}", full_path.display()),
                "scope_denied",
                false,
                &msg,
            );
            let output = if sys_proc {
                format!("DENIED: {msg}. {SYS_PROC_HINT}")
            } else {
                format!("DENIED: {msg}")
            };
            return EffectOutcome {
                ok: false,
                status: "denied".to_string(),
                output,
                audit_id,
            };
        }
        if full_path.is_dir() {
            let disp = raw_path.trim();
            return EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: format!(
                    "ERROR: '{disp}' is a directory; use list_dir(path=...) or fs_inspect(op='ls', path=...)"
                ),
                audit_id: Uuid::new_v4().to_string(),
            };
        }
        let offset = args
            .get("offset")
            .and_then(|v| v.as_u64())
            .unwrap_or(1)
            .max(1) as usize;
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(200)
            .clamp(1, 500) as usize;
        let path = full_path.clone();
        let read_res = tokio::task::spawn_blocking(move || {
            if let Ok((Some(kind), _)) = crate::vision::picture_file(&path) {
                return Err(std::io::Error::other(format!(
                    "this is a {kind} picture, not text; use view_image with the same path to see it"
                )));
            }
            if crate::pdf::is_pdf(&path) {
                return Ok(None);
            }
            read_file_lines_bounded(&path, offset, limit).map(Some)
        })
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)));
        let read_res = match read_res {
            Ok(Some(text)) => Ok(text),
            Ok(None) => crate::pdf::read(&full_path)
                .await
                .and_then(|text| number_lines_bounded(text.as_bytes(), offset, limit)),
            Err(e) => Err(e),
        };
        match read_res {
            Ok(out_buf) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&out_buf),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => {
                let output = if sys_proc {
                    format!("read_file error: {e}. {SYS_PROC_HINT}")
                } else {
                    format!("read_file error: {e}")
                };
                EffectOutcome {
                    ok: false,
                    status: "error".to_string(),
                    output,
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
        }
    }

    /// Check that a picture may be opened and can be shown. Its last line names the file, which
    /// `attach_viewed_picture` then puts into the message.
    pub async fn execute_view_image(ctx: &ToolExecutionContext<'_>, args: &Value) -> EffectOutcome {
        let done =
            |ok: bool, status: &str, output: String, audit_id: Option<String>| EffectOutcome {
                ok,
                status: status.to_string(),
                output: ctx.scrub(&output),
                audit_id: audit_id.unwrap_or_else(|| Uuid::new_v4().to_string()),
            };
        let arg = |key: &str| args.get(key).and_then(|v| v.as_str()).unwrap_or("").trim();
        let raw_path = arg("path");
        // A line break would let a file name add a line of its own to the output.
        if raw_path.is_empty() || raw_path.chars().any(char::is_control) {
            let msg = "ERROR: view_image requires the 'path' of a picture (e.g. {\"path\": \"/tmp/shot.png\"}).";
            return done(false, "error", msg.to_string(), None);
        }
        let base = resolve_tool_path(ctx.cwd, arg("cwd"));
        let full_path = resolve_tool_path(&base.to_string_lossy(), raw_path);
        if let Err(e) = enforce_scope_read_path_for_def(ctx.scope, &ctx.data_dir, &full_path) {
            let msg = e.to_string();
            let audit_id = ctx.effects.record_custom_audit(
                ctx.session_id,
                "view_image",
                &format!("view_image {}", full_path.display()),
                "scope_denied",
                false,
                &msg,
            );
            return done(false, "denied", format!("DENIED: {msg}"), Some(audit_id));
        }
        let shown = full_path.display().to_string();
        let checked = tokio::task::spawn_blocking(move || crate::vision::check_picture(&full_path))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        match checked {
            Ok((kind, len)) => {
                let out = format!("Picture ({kind}, {len} bytes):\n[tool_image_path: {shown}]");
                done(true, "ok", out, None)
            }
            Err(e) => done(false, "error", format!("view_image error: {e}"), None),
        }
    }

    pub async fn execute_search_files(
        ctx: &ToolExecutionContext<'_>,
        args: &Value,
    ) -> EffectOutcome {
        let pattern = ["pattern", "query", "regex"]
            .into_iter()
            .find_map(|k| {
                args.get(k)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("");
        let glob_arg = ["glob", "file_glob"]
            .into_iter()
            .find_map(|k| {
                args.get(k)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(ToString::to_string);
        if pattern.is_empty() && glob_arg.is_none() {
            return EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: "ERROR: search_files requires a non-empty 'pattern' (for content search) or 'glob' (for file name search). Example: {\"pattern\": \"fn main\", \"path\": \".\"} or {\"target\": \"files\", \"glob\": \"*.rs\", \"path\": \".\"}".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            };
        }
        let base_raw = ["path", "dir", "directory"]
            .into_iter()
            .find_map(|k| {
                args.get(k)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(".");
        let full_path = resolve_tool_path(ctx.cwd, base_raw);
        let sys_proc = is_sys_or_proc_path(base_raw, &full_path);
        if let Err(e) = enforce_scope_read_path_for_def(ctx.scope, &ctx.data_dir, &full_path) {
            let msg = e.to_string();
            let audit_id = ctx.effects.record_custom_audit(
                ctx.session_id,
                "search_files",
                &format!("search_files {}", full_path.display()),
                "scope_denied",
                false,
                &msg,
            );
            let output = if sys_proc {
                format!("DENIED: {msg}. {SYS_PROC_HINT}")
            } else {
                format!("DENIED: {msg}")
            };
            return EffectOutcome {
                ok: false,
                status: "denied".to_string(),
                output,
                audit_id,
            };
        }
        let target = args
            .get("target")
            .and_then(|v| v.as_str())
            .unwrap_or("content");
        let ignore_case = args
            .get("ignore_case")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        match run_search_files_cross_platform(
            full_path,
            pattern.to_string(),
            target.to_string(),
            glob_arg,
            ignore_case,
        )
        .await
        {
            Ok(clipped) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&clipped),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => {
                let output = if sys_proc {
                    format!("search_files error: {e}. {SYS_PROC_HINT}")
                } else {
                    format!("search_files error: {e}")
                };
                EffectOutcome {
                    ok: false,
                    status: "error".to_string(),
                    output,
                    audit_id: Uuid::new_v4().to_string(),
                }
            }
        }
    }

    pub fn execute_load_skill(ctx: &ToolExecutionContext<'_>, args: &Value) -> EffectOutcome {
        let name = args
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            return EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: "load_skill requires a non-empty skill name.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            };
        }
        let reg = SkillRegistry::scan(&ctx.data_dir, Path::new(ctx.cwd));
        let (ok, output) = format_loaded_skill(&reg, name);
        EffectOutcome {
            ok,
            status: if ok { "ok" } else { "error" }.to_string(),
            output: ctx.scrub(&output),
            audit_id: Uuid::new_v4().to_string(),
        }
    }

    /// Handle `mcp_plugin` discovery actions (`list`, `describe`) and validate `call`.
    /// Returns `None` for valid `action = "call"` so the caller routes it through
    /// `tool_call_to_effect_with_cwd` + `execute_effect_with_plugins` (preserving full policy,
    /// approval, scope enforcement, Kindle origin injection, and audit logging).
    pub async fn execute_mcp_plugin_meta(
        ctx: &ToolExecutionContext<'_>,
        args: &Value,
    ) -> Option<EffectOutcome> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let allowed_plugins = ctx
            .scope
            .filter(|s| !s.enabled_plugins.is_empty())
            .map(|s| s.enabled_plugins.as_slice());
        match action.as_str() {
            "list" => {
                let reg = ctx.plugins.lock().await;
                let catalog = reg.deferred_plugin_catalog(allowed_plugins, &[]);
                let out = if catalog.is_empty() {
                    "No MCP plugins available in the active scope.".to_string()
                } else {
                    catalog
                };
                Some(EffectOutcome {
                    ok: true,
                    status: "ok".to_string(),
                    output: ctx.scrub(&out),
                    audit_id: Uuid::new_v4().to_string(),
                })
            }
            "describe" => {
                let plugin = args
                    .get("plugin")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                PluginRegistry::wait_while_starting(
                    ctx.plugins,
                    Some(plugin),
                    modesty_plugins::MCP_STDIO_RPC_TIMEOUT,
                )
                .await;
                let reg = ctx.plugins.lock().await;
                match reg.describe_plugin(plugin, allowed_plugins) {
                    Ok(desc) => Some(EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: ctx.scrub(&desc),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                    Err(e) => Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: ctx.scrub(&e.to_string()),
                        audit_id: Uuid::new_v4().to_string(),
                    }),
                }
            }
            "call" => {
                let plugin = args
                    .get("plugin")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let tool = args
                    .get("tool")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if plugin.is_empty() || tool.is_empty() {
                    Some(EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: "mcp_plugin(action='call') requires non-empty 'plugin' and 'tool'."
                            .to_string(),
                        audit_id: Uuid::new_v4().to_string(),
                    })
                } else {
                    None
                }
            }
            _ => Some(EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: "mcp_plugin requires action: 'list', 'describe', or 'call'.".to_string(),
                audit_id: Uuid::new_v4().to_string(),
            }),
        }
    }

    pub async fn execute_hindsight_recall(
        ctx: &ToolExecutionContext<'_>,
        args: &Value,
    ) -> EffectOutcome {
        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
        let budget = args.get("budget").and_then(|v| v.as_str()).unwrap_or("mid");
        let hs = ctx.hindsight_for_scope();
        match hs.recall(query, budget, 1200).await {
            Ok(out) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&out),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: format!("hindsight_recall error: {e}"),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub async fn execute_hindsight_retain(
        ctx: &ToolExecutionContext<'_>,
        args: &Value,
    ) -> EffectOutcome {
        let raw = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
        let context_str = args.get("context").and_then(|v| v.as_str());
        let to_shared = args
            .get("shared")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if to_shared && ctx.scope.is_some_and(|s| s.no_rsi_export) {
            let sname = ctx.scope.map(|s| s.name.as_str()).unwrap_or("private");
            let msg = format!(
                "DENIED: cannot retain to shared firm Hindsight bank from private scope '{sname}' (no_rsi_export=true); omit shared=true to retain into this scope's isolated bank."
            );
            let audit_id = ctx.effects.record_custom_audit(
                ctx.session_id,
                "hindsight_retain",
                "hindsight_retain shared=true",
                "scope_denied",
                false,
                &msg,
            );
            return EffectOutcome {
                ok: false,
                status: "scope_denied".to_string(),
                output: msg,
                audit_id,
            };
        }
        let clean = ctx.scrub(raw);
        let mut hs = ctx.hindsight_for_scope();
        if to_shared {
            if let Some(shared_bank) = ctx
                .hindsight_shared_bank
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                hs = hs.with_bank(shared_bank);
            }
        }
        match hs.retain(&clean, context_str, None).await {
            Ok(out) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&out),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: format!("hindsight_retain error: {e}"),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub async fn execute_hindsight_reflect(
        ctx: &ToolExecutionContext<'_>,
        args: &Value,
    ) -> EffectOutcome {
        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
        let budget = args.get("budget").and_then(|v| v.as_str()).unwrap_or("mid");
        let hs = ctx.hindsight_for_scope();
        match hs.reflect(query, budget).await {
            Ok(out) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&out),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: format!("hindsight_reflect error: {e}"),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    pub async fn execute_hindsight_thoughts(
        ctx: &ToolExecutionContext<'_>,
        args: &Value,
    ) -> EffectOutcome {
        let session_id = args
            .get("session_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(ctx.session_id);
        let messages: Vec<Value> = args
            .get("messages")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let turn_end = args
            .get("turn_end")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let hs = ctx.hindsight_for_scope();
        match hs.thoughts(session_id, &messages, turn_end).await {
            Ok(out) => EffectOutcome {
                ok: true,
                status: "ok".to_string(),
                output: ctx.scrub(&out),
                audit_id: Uuid::new_v4().to_string(),
            },
            Err(e) => EffectOutcome {
                ok: false,
                status: "error".to_string(),
                output: format!("hindsight_thoughts error: {e}"),
                audit_id: Uuid::new_v4().to_string(),
            },
        }
    }

    /// Execute an [`EffectRequest`], routing [`EffectRequest::PluginTool`] through detached
    /// MCP plugin clients with scope enforcement, Kindle page origin injection, secret scrubbing,
    /// private-scope audit redaction, and audit logging.
    pub async fn execute_effect_with_plugins(
        ctx: &ToolExecutionContext<'_>,
        req: &EffectRequest,
        decision_label: &str,
        heartbeat_tx: Option<tokio::sync::mpsc::UnboundedSender<modesty_effects::EffectHeartbeat>>,
    ) -> EffectOutcome {
        if let EffectRequest::PluginTool {
            plugin, tool, args, ..
        } = req
        {
            let qualified = format!("mcp__{plugin}__{tool}");
            if plugin.eq_ignore_ascii_case("external") {
                let msg = unknown_external_tool_message(&qualified).unwrap_or_else(|| {
                    format!("ERROR: unknown external tool '{qualified}'; omit 'mcp__external__' prefix.")
                });
                let audit_id = ctx.effects.record_custom_audit(
                    ctx.session_id,
                    "plugin_tool",
                    &format!("plugin {plugin}.{tool}"),
                    decision_label,
                    false,
                    &msg,
                );
                return EffectOutcome {
                    ok: false,
                    status: "error".to_string(),
                    output: msg,
                    audit_id,
                };
            }
            // Resolve & detach per-plugin client handle under a brief lock, then DROP
            // `ctx.plugins.lock()` BEFORE performing stdio/HTTP MCP RPC I/O!
            let resolved = {
                let reg = ctx.plugins.lock().await;
                reg.resolve_qualified_client(&qualified)
            };
            let (res_plugin, res_tool, client) = match resolved {
                Ok(v) => v,
                Err(e) => {
                    let scrubbed = ctx.scrub(&e.to_string());
                    let audit_id = ctx.effects.record_custom_audit(
                        ctx.session_id,
                        "plugin_tool",
                        &format!("plugin {plugin}.{tool}"),
                        decision_label,
                        false,
                        &scrubbed,
                    );
                    return EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output: scrubbed,
                        audit_id,
                    };
                }
            };

            if let Err(e) = enforce_scope_plugin_for_def(ctx.scope, &res_plugin) {
                let scrubbed = ctx.scrub(&e.to_string());
                let audit_id = ctx.effects.record_custom_audit(
                    ctx.session_id,
                    "plugin_tool",
                    &format!("plugin {res_plugin}.{res_tool}"),
                    "scope_denied",
                    false,
                    &scrubbed,
                );
                return EffectOutcome {
                    ok: false,
                    status: "denied".to_string(),
                    output: format!("DENIED: {scrubbed}"),
                    audit_id,
                };
            }

            let effective_args = ModestyRuntime::inject_kindle_page_origin(
                &res_plugin,
                &res_tool,
                args,
                ctx.session_id,
                ctx.session_title,
            );
            let is_private_scope = ctx.scope.is_some_and(|s| s.no_rsi_export);
            let audit_summary = if is_private_scope {
                format!("plugin {res_plugin}.{res_tool} (redacted: private scope)")
            } else {
                let args_scrubbed = ctx.scrub(&effective_args.to_string());
                let args_preview = &args_scrubbed
                    [..args_scrubbed.floor_char_boundary(args_scrubbed.len().min(300))];
                format!("plugin {res_plugin}.{res_tool} args={args_preview}")
            };

            return match PluginRegistry::call_tool_detached(client, &res_tool, effective_args).await
            {
                Ok(out) => {
                    let scrubbed = ctx.scrub(&out);
                    let audit_out = if is_private_scope {
                        "[redacted: private scope]".to_string()
                    } else {
                        scrubbed.clone()
                    };
                    let audit_id = ctx.effects.record_custom_audit(
                        ctx.session_id,
                        "plugin_tool",
                        &audit_summary,
                        decision_label,
                        true,
                        &audit_out,
                    );
                    EffectOutcome {
                        ok: true,
                        status: "ok".to_string(),
                        output: scrubbed,
                        audit_id,
                    }
                }
                Err(e) => {
                    let scrubbed = ctx.scrub(&e.to_string());
                    let audit_out = if is_private_scope {
                        "[error redacted: private scope]".to_string()
                    } else {
                        scrubbed.clone()
                    };
                    let audit_id = ctx.effects.record_custom_audit(
                        ctx.session_id,
                        "plugin_tool",
                        &audit_summary,
                        decision_label,
                        false,
                        &audit_out,
                    );
                    let output = enrich_plugin_tool_error(&res_plugin, &res_tool, &scrubbed);
                    EffectOutcome {
                        ok: false,
                        status: "error".to_string(),
                        output,
                        audit_id,
                    }
                }
            };
        }
        ctx.effects
            .execute(ctx.session_id, req, decision_label, heartbeat_tx)
            .await
    }
}

/// Append a concise, actionable recovery hint to known recurring MCP plugin failure modes
/// without altering the raw error logged to the audit chain.
pub(crate) fn enrich_plugin_tool_error(plugin: &str, tool: &str, raw_err: &str) -> String {
    let low = raw_err.to_ascii_lowercase();
    let hint = if low.contains("scheme 'file' is not allowed")
        || (low.contains("ssrf refused") && low.contains("file"))
    {
        Some("browser tools only accept http/https URLs; use read_file or fs_inspect for local files, or pass allow_localhost=true for 127.0.0.1/localhost.")
    } else if low.contains("unfinished message") || (low.contains("409") && low.contains("receipt"))
    {
        Some("a prior message is still in flight; check or acknowledge its receipt before sending another message instead of retrying the same call.")
    } else if low.contains("timed out") || low.contains("timeout") {
        Some("plugin RPC timed out; check plugin health or narrow the request before retrying.")
    } else if low.contains("no module named")
        || low.contains("http request to plugin")
        || low.contains("connection refused")
    {
        Some("plugin runtime dependency or backing service is unavailable; do not retry blindly—report the missing runtime/service or use another tool.")
    } else {
        None
    };
    match hint {
        Some(h) => format!("{raw_err}\n[Hint for {plugin}.{tool}: {h}]"),
        None => raw_err.to_string(),
    }
}

pub(crate) fn read_file_lines_bounded(
    path: &Path,
    offset: usize,
    limit: usize,
) -> std::io::Result<String> {
    let file = std::fs::File::open(path)?;
    number_lines_bounded(std::io::BufReader::new(file), offset, limit)
}

fn number_lines_bounded(
    mut reader: impl std::io::BufRead,
    offset: usize,
    limit: usize,
) -> std::io::Result<String> {
    use std::fmt::Write as _;
    const MAX_LINE_BYTES: usize = 16 * 1024;
    const MAX_TOTAL_BYTES: usize = 512 * 1024;
    let mut raw_buf = Vec::with_capacity(512);
    let mut out_buf = String::new();
    let mut total_lines = 0usize;
    let mut emitted = 0usize;
    let mut first_line = 0usize;
    let mut last_line = 0usize;
    let mut hit_byte_cap = false;
    loop {
        raw_buf.clear();
        let n = reader.read_until(b'\n', &mut raw_buf)?;
        if n == 0 {
            break;
        }
        total_lines += 1;
        if total_lines < offset {
            continue;
        }
        if emitted >= limit {
            continue;
        }
        if out_buf.len() >= MAX_TOTAL_BYTES {
            hit_byte_cap = true;
            continue;
        }
        if raw_buf.ends_with(b"\n") {
            raw_buf.pop();
            if raw_buf.ends_with(b"\r") {
                raw_buf.pop();
            }
        }
        let truncated_line = raw_buf.len() > MAX_LINE_BYTES;
        let slice = if truncated_line {
            &raw_buf[..MAX_LINE_BYTES]
        } else {
            &raw_buf[..]
        };
        let line_str = String::from_utf8_lossy(slice);
        if !out_buf.is_empty() {
            out_buf.push('\n');
        }
        let _ = write!(&mut out_buf, "{:>4}| {}", total_lines, line_str);
        if truncated_line {
            out_buf.push_str(" ...[line truncated]");
        }
        if first_line == 0 {
            first_line = total_lines;
        }
        last_line = total_lines;
        emitted += 1;
    }
    if total_lines == 0 {
        return Ok("[empty file: 0 lines]".to_string());
    }
    if emitted == 0 {
        return Ok(format!(
            "[EOF: offset {offset} > {total_lines} total lines; 0 lines remaining]"
        ));
    }
    let remaining = total_lines.saturating_sub(last_line);
    if hit_byte_cap {
        let _ = write!(
            &mut out_buf,
            "\n[lines {first_line}-{last_line} of {total_lines}; output capped at 512 KiB; {remaining} line(s) remaining]"
        );
    } else {
        let _ = write!(
            &mut out_buf,
            "\n[lines {first_line}-{last_line} of {total_lines}; {remaining} line(s) remaining]"
        );
    }
    Ok(out_buf)
}

pub(crate) fn simple_glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Whether a file name passes a glob such as `*.pdf`, `docs/**/*.md`, `*.{pdf,txt}` or `!*.log`.
/// Folders in the glob are not compared.
pub(crate) fn glob_allows(glob: &str, name: &str) -> bool {
    let (wanted, glob) = match glob.strip_prefix('!') {
        Some(rest) => (false, rest),
        None => (true, glob),
    };
    let glob = glob.rsplit('/').next().unwrap_or(glob);
    let choices = glob
        .split_once('{')
        .and_then(|(before, rest)| Some((before, rest.split_once('}')?)));
    let matched = match choices {
        Some((before, (choices, after))) => choices
            .split(',')
            .any(|choice| simple_glob_match(&format!("{before}{choice}{after}"), name)),
        None => simple_glob_match(glob, name),
    };
    matched == wanted
}

/// Finds a pattern where ripgrep does not search: in PDFs, and everywhere when it is missing.
pub(crate) struct LineMatcher {
    pattern: regex_lite::Regex,
    /// The regex only knows upper and lower case of plain English letters.
    lower: Option<String>,
}

impl LineMatcher {
    pub(crate) fn new(pattern: &str, ignore_case: bool) -> Result<Self, regex_lite::Error> {
        let build = |pattern: &str| {
            regex_lite::RegexBuilder::new(pattern)
                .case_insensitive(ignore_case)
                .build()
        };
        Ok(Self {
            pattern: build(pattern).or_else(|_| build(&regex_lite::escape(pattern)))?,
            lower: ignore_case.then(|| pattern.to_lowercase()),
        })
    }

    pub(crate) fn matches(&self, line: &str) -> bool {
        self.pattern.is_match(line)
            || self
                .lower
                .as_ref()
                .is_some_and(|lower| line.to_lowercase().contains(lower))
    }
}

pub(crate) fn should_skip_search_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | "node_modules" | ".cache" | "__pycache__"
    )
}

pub(crate) fn walk_files_matching(
    root: &Path,
    glob: &str,
    max_depth: usize,
    max_hits: usize,
) -> Vec<String> {
    fn recurse(
        dir: &Path,
        glob: &str,
        depth: usize,
        max_depth: usize,
        max_hits: usize,
        out: &mut Vec<String>,
    ) {
        if out.len() >= max_hits || depth > max_depth {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            if out.len() >= max_hits {
                break;
            }
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir && should_skip_search_dir(&name_str) {
                continue;
            }
            if glob_allows(glob, &name_str) {
                out.push(path.to_string_lossy().to_string());
            }
            if is_dir {
                recurse(&path, glob, depth + 1, max_depth, max_hits, out);
            }
        }
    }
    let mut out = Vec::new();
    if root.is_file() {
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if glob_allows(glob, &name) {
            out.push(root.to_string_lossy().to_string());
        }
        return out;
    }
    recurse(root, glob, 1, max_depth, max_hits, &mut out);
    out
}

pub(crate) fn walk_content_matching(
    root: &Path,
    matcher: &LineMatcher,
    glob: Option<&str>,
    max_hits: usize,
) -> Vec<String> {
    const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
    struct SearchQuery<'a> {
        matcher: &'a LineMatcher,
        glob: Option<&'a str>,
        max_hits: usize,
    }
    fn scan_file(path: &Path, query: &SearchQuery<'_>, out: &mut Vec<String>) {
        if out.len() >= query.max_hits {
            return;
        }
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return;
        }
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        if bytes.iter().take(4096).any(|&b| b == 0) || bytes.starts_with(b"%PDF-") {
            return; // skip binary files; PDFs are searched by `crate::pdf`
        }
        let text = String::from_utf8_lossy(&bytes);
        let disp = path.to_string_lossy();
        for (idx, line) in text.lines().enumerate() {
            if out.len() >= query.max_hits {
                break;
            }
            if query.matcher.matches(line) {
                let clipped: String = line.chars().take(400).collect();
                out.push(format!("{disp}:{}:{clipped}", idx + 1));
            }
        }
    }
    fn recurse(dir: &Path, query: &SearchQuery<'_>, depth: usize, out: &mut Vec<String>) {
        if out.len() >= query.max_hits || depth > 8 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            if out.len() >= query.max_hits {
                break;
            }
            let path = entry.path();
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                if !should_skip_search_dir(&name_str) {
                    recurse(&path, query, depth + 1, out);
                }
                continue;
            }
            if let Some(g) = query.glob {
                if !glob_allows(g, &name_str) {
                    continue;
                }
            }
            scan_file(&path, query, out);
        }
    }
    let query = SearchQuery {
        matcher,
        glob,
        max_hits,
    };
    let mut out = Vec::new();
    if root.is_file() {
        scan_file(root, &query, &mut out);
        return out;
    }
    recurse(root, &query, 0, &mut out);
    out
}

pub(crate) async fn run_search_files_cross_platform(
    full_path: PathBuf,
    pattern: String,
    target: String,
    glob_arg: Option<String>,
    ignore_case: bool,
) -> std::io::Result<String> {
    if target == "files" || (pattern.is_empty() && glob_arg.is_some()) {
        let g = glob_arg.unwrap_or_else(|| {
            if pattern.is_empty() {
                "*".to_string()
            } else {
                pattern.clone()
            }
        });
        let hits = tokio::task::spawn_blocking(move || walk_files_matching(&full_path, &g, 5, 120))
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        return Ok(hits.join("\n"));
    }

    let matcher = LineMatcher::new(&pattern, ignore_case).map_err(std::io::Error::other)?;
    let (texts, pdfs) = tokio::join!(
        search_texts(&full_path, &pattern, glob_arg.clone(), ignore_case),
        crate::pdf::search(full_path.clone(), &matcher, glob_arg.clone()),
    );
    let mut hits = match texts {
        Ok(hits) => hits,
        // What the PDFs gave is still worth having.
        Err(e) if !pdfs.is_empty() => vec![format!("[{e}]")],
        Err(e) => return Err(e),
    };
    hits.truncate(MAX_SEARCH_HITS - pdfs.len().min(MAX_SEARCH_HITS));
    hits.extend(pdfs);
    Ok(hits.join("\n"))
}

const MAX_SEARCH_HITS: usize = 120;

/// Everything but PDFs.
async fn search_texts(
    root: &Path,
    pattern: &str,
    glob: Option<String>,
    ignore_case: bool,
) -> std::io::Result<Vec<String>> {
    if crate::pdf::is_pdf(root) {
        return Ok(Vec::new());
    }
    let mut c = tokio::process::Command::new("rg");
    c.arg("-n")
        .arg("--no-heading")
        .arg("--hidden")
        .arg("--max-columns")
        .arg("400")
        .arg("-g")
        .arg("!**/target/**")
        .arg("-g")
        .arg("!**/.cache/**");
    if ignore_case {
        c.arg("-i");
    }
    if let Some(ref g) = glob {
        c.arg("-g").arg(g);
    }
    // After the other globs, because the last one that fits decides.
    c.arg("-g").arg("!*.[pP][dD][fF]");
    c.arg("-e").arg(pattern).arg(root).kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    match tokio::time::timeout(std::time::Duration::from_secs(25), c.output()).await {
        Ok(Ok(o)) => Ok(String::from_utf8_lossy(&o.stdout)
            .lines()
            .take(MAX_SEARCH_HITS)
            .map(str::to_string)
            .collect()),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            // Ripgrep is not installed on this workstation; run bounded pure-Rust search.
            let matcher = LineMatcher::new(pattern, ignore_case).map_err(std::io::Error::other)?;
            let root = root.to_path_buf();
            tokio::task::spawn_blocking(move || {
                walk_content_matching(&root, &matcher, glob.as_deref(), MAX_SEARCH_HITS)
            })
            .await
            .map_err(|err| std::io::Error::other(err.to_string()))
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "search_files timed out after 25s - narrow the path or add a glob filter",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ModestyConfig;
    use modesty_effects::{AuditLog, EffectPolicy};
    use modesty_plugins::{McpClient, McpStdioClient, PluginManifest, PluginTransport};
    use std::collections::BTreeMap;

    const ALLOWLIST_MOCK_MCP: &str = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": msg["id"], "result": {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "mock", "version": "0.1"}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": msg["id"], "result": {"tools": [
            {"name": "allowed", "description": "allowed", "inputSchema": {"type": "object"}},
            {"name": "excluded", "description": "excluded", "inputSchema": {"type": "object"}}
        ]}}
    elif method == "tools/call":
        name = msg.get("params", {}).get("name", "")
        resp = {"jsonrpc": "2.0", "id": msg["id"], "result": {"content": [{"type": "text", "text": "called:%s" % name}]}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

    #[tokio::test]
    async fn plugin_tool_allowed_by_tools_include_resolves_and_excluded_is_rejected() {
        let command = if cfg!(windows) { "python" } else { "python3" };
        if std::process::Command::new(command)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_err()
        {
            eprintln!("skipping: python3 unavailable for mock MCP server");
            return;
        }

        let manifest = PluginManifest {
            name: "mock".into(),
            transport: PluginTransport::Stdio,
            command: command.to_string(),
            args: vec![
                "-u".to_string(),
                "-c".to_string(),
                ALLOWLIST_MOCK_MCP.to_string(),
            ],
            url: None,
            headers: BTreeMap::new(),
            env: BTreeMap::new(),
            secret_scopes: vec![],
            description: "allowlist mock".into(),
            enabled: true,
            eager: false,
            cwd: None,
            tools_include: vec!["allowed".into()],
            read_only_tools: vec![],
            connector_id: None,
            oauth: None,
            allow_ssh_agent: false,
        };
        let mut client = McpStdioClient::spawn(&manifest, &BTreeMap::new())
            .await
            .expect("spawn mock server");
        client.initialize().await.expect("initialize mock server");
        let tools = client.list_tools().await.expect("list mock tools");

        let mut reg = PluginRegistry::new();
        reg.register_manifest(manifest);
        reg.register_connected(
            "mock".to_string(),
            McpClient::Stdio(Box::new(client)),
            tools,
        );

        let config = ModestyConfig::default();
        let redactor = Arc::new(std::sync::RwLock::new(SecretRedactor::new(vec![])));
        let audit = Arc::new(AuditLog::in_memory().expect("in-memory audit log"));
        let effects =
            EffectEngine::new(EffectPolicy::default(), audit, Arc::clone(&redactor), None);
        let hindsight = HindsightClient::new(&config);
        let plugins = Mutex::new(reg);
        let ctx = ToolExecutionContext {
            session_id: "allowlist-test",
            session_title: None,
            cwd: ".",
            data_dir: PathBuf::from("."),
            scope: None,
            effects: &effects,
            plugins: &plugins,
            hindsight: &hindsight,
            hindsight_shared_bank: None,
            redactor: &redactor,
        };

        let allowed_req = EffectRequest::PluginTool {
            plugin: "mock".into(),
            tool: "allowed".into(),
            args: serde_json::json!({}),
            read_only: true,
        };
        let allowed =
            BuiltinToolExecutor::execute_effect_with_plugins(&ctx, &allowed_req, "auto", None)
                .await;
        assert!(
            allowed.ok,
            "allowed tool should resolve: {}",
            allowed.output
        );
        assert_eq!(allowed.output, "called:allowed");

        let excluded_req = EffectRequest::PluginTool {
            plugin: "mock".into(),
            tool: "excluded".into(),
            args: serde_json::json!({}),
            read_only: true,
        };
        let excluded =
            BuiltinToolExecutor::execute_effect_with_plugins(&ctx, &excluded_req, "auto", None)
                .await;
        assert!(!excluded.ok, "excluded tool must be rejected");
        assert!(
            excluded.output.contains("tools_include allowlist"),
            "expected allowlist error, got: {}",
            excluded.output
        );
        assert!(
            !excluded.output.contains("called:excluded"),
            "excluded tool must not be invoked; got: {}",
            excluded.output
        );
    }

    #[tokio::test]
    async fn read_file_and_search_files_emit_actionable_directory_sys_proc_and_param_hints() {
        let dir = tempfile::tempdir().unwrap();
        let subdir = dir.path().join("sub");
        std::fs::create_dir_all(&subdir).unwrap();
        std::fs::write(subdir.join("hello.rs"), "pub fn greet() {}\n").unwrap();

        let config = ModestyConfig::default();
        let redactor = Arc::new(std::sync::RwLock::new(SecretRedactor::new(vec![])));
        let audit = Arc::new(AuditLog::in_memory().expect("in-memory audit log"));
        let effects =
            EffectEngine::new(EffectPolicy::default(), audit, Arc::clone(&redactor), None);
        let hindsight = HindsightClient::new(&config);
        let plugins = Mutex::new(PluginRegistry::new());
        let scope = crate::scopes::ScopeDefinition {
            name: "code".into(),
            label: "Code".into(),
            description: String::new(),
            allowed_roots: vec![dir.path().to_string_lossy().into_owned()],
            denied_subpaths: vec![],
            enabled_plugins: vec![],
            hindsight_bank: String::new(),
            no_rsi_export: false,
            local_only: false,
            allow_web_egress: true,
            restrict_plugins: false,
            locked_reason: None,
            accent_hint: String::new(),
            verification: None,
        };
        let cwd_str = dir.path().to_string_lossy().into_owned();
        let ctx = ToolExecutionContext {
            session_id: "hints-test",
            session_title: None,
            cwd: &cwd_str,
            data_dir: dir.path().to_path_buf(),
            scope: Some(&scope),
            effects: &effects,
            plugins: &plugins,
            hindsight: &hindsight,
            hindsight_shared_bank: None,
            redactor: &redactor,
        };

        // 1. read_file on a directory gives exact list_dir/fs_inspect hint.
        let dir_out =
            BuiltinToolExecutor::execute_read_file(&ctx, &serde_json::json!({"path": "sub"})).await;
        assert!(!dir_out.ok);
        assert_eq!(
            dir_out.output,
            "ERROR: 'sub' is a directory; use list_dir(path=...) or fs_inspect(op='ls', path=...)"
        );

        // 2. read_file on /sys/... or /proc/... scope denial gives terminal/sys_probe hint.
        let sys_out = BuiltinToolExecutor::execute_read_file(
            &ctx,
            &serde_json::json!({"path": "/sys/class/input/event6/device/inhibited"}),
        )
        .await;
        assert!(!sys_out.ok);
        assert!(sys_out
            .output
            .contains("use terminal (cat/head) or sys_probe"));

        let proc_out = BuiltinToolExecutor::execute_read_file(
            &ctx,
            &serde_json::json!({"path": "/proc/1/status"}),
        )
        .await;
        assert!(!proc_out.ok);
        assert!(proc_out
            .output
            .contains("use terminal (cat/head) or sys_probe"));

        // 3. read_file on /sys/... I/O error without scope restriction also includes hint.
        let unscoped_ctx = ToolExecutionContext { scope: None, ..ctx };
        let sys_io = BuiltinToolExecutor::execute_read_file(
            &unscoped_ctx,
            &serde_json::json!({"path": "/sys/nonexistent_modesty_probe_attr"}),
        )
        .await;
        assert!(!sys_io.ok);
        assert!(sys_io
            .output
            .contains("use terminal (cat/head) or sys_probe"));

        // 4. search_files with empty pattern and glob returns exact parameter hint.
        let empty_sf =
            BuiltinToolExecutor::execute_search_files(&unscoped_ctx, &serde_json::json!({})).await;
        assert!(!empty_sf.ok);
        assert!(empty_sf.output.contains("'pattern'"));
        assert!(empty_sf.output.contains("'glob'"));

        // 5. search_files with query/dir/file_glob aliases succeeds directly.
        let alias_sf = BuiltinToolExecutor::execute_search_files(
            &unscoped_ctx,
            &serde_json::json!({"query": "greet", "dir": "sub", "file_glob": "*.rs"}),
        )
        .await;
        assert!(alias_sf.ok, "unexpected: {}", alias_sf.output);
        assert!(alias_sf.output.contains("pub fn greet()"));
    }

    #[test]
    fn enrich_plugin_tool_error_adds_targeted_recovery_hints() {
        let ssrf = enrich_plugin_tool_error(
            "browser",
            "browser_open",
            "RPC error from 'browser': SSRF refused: scheme 'file' is not allowed",
        );
        assert!(ssrf.contains("read_file") && ssrf.contains("allow_localhost=true"));

        let relay = enrich_plugin_tool_error(
            "fleet",
            "fleet_send",
            "Fleet relay HTTP 409: Sender or recipient has an unfinished message; check its receipt first",
        );
        assert!(relay.contains("receipt") && relay.contains("in flight"));

        let timeout = enrich_plugin_tool_error(
            "fleet",
            "fleet_inbox",
            "RPC 'tools/call' to plugin 'fleet' timed out after 30s",
        );
        assert!(timeout.contains("timed out") && timeout.contains("Hint for fleet.fleet_inbox"));

        let missing_mod = enrich_plugin_tool_error(
            "cua-pointer",
            "cua_click",
            "RPC error from 'cua-pointer': No module named 'msgpack'",
        );
        assert!(missing_mod.contains("unavailable"));

        let generic = enrich_plugin_tool_error("github", "gh_get_pr", "404 Not Found");
        assert_eq!(generic, "404 Not Found");
    }

    #[test]
    fn read_file_lines_bounded_emits_total_and_remaining_footers() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Empty file
        let empty = dir.path().join("empty.txt");
        std::fs::write(&empty, "").unwrap();
        assert_eq!(
            read_file_lines_bounded(&empty, 1, 200).unwrap(),
            "[empty file: 0 lines]"
        );

        // 2. Normal read (full file fits)
        let normal = dir.path().join("normal.txt");
        std::fs::write(&normal, "alpha\nbeta\ngamma\ndelta\n").unwrap();
        let norm_out = read_file_lines_bounded(&normal, 1, 200).unwrap();
        assert!(norm_out.contains("   1| alpha"));
        assert!(norm_out.contains("   4| delta"));
        assert!(
            norm_out.ends_with("\n[lines 1-4 of 4; 0 line(s) remaining]"),
            "unexpected normal footer: {norm_out}"
        );

        // 3. Bounded read (offset + limit < total lines)
        let bounded_out = read_file_lines_bounded(&normal, 2, 2).unwrap();
        assert!(bounded_out.contains("   2| beta"));
        assert!(bounded_out.contains("   3| gamma"));
        assert!(!bounded_out.contains("delta"));
        assert!(
            bounded_out.ends_with("\n[lines 2-3 of 4; 1 line(s) remaining]"),
            "unexpected bounded footer: {bounded_out}"
        );

        // 4. Past-EOF read
        let eof_out = read_file_lines_bounded(&normal, 10, 50).unwrap();
        assert_eq!(
            eof_out,
            "[EOF: offset 10 > 4 total lines; 0 lines remaining]"
        );

        // 5. Byte-capped read (> 512 KiB before limit reached) still counts to EOF
        let big = dir.path().join("big.txt");
        let long_line = "x".repeat(15_000);
        let big_body = (0..50)
            .map(|_| long_line.as_str())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(&big, big_body).unwrap();
        let capped_out = read_file_lines_bounded(&big, 1, 500).unwrap();
        assert!(
            capped_out.contains("of 50; output capped at 512 KiB;"),
            "expected byte-cap footer with total 50, got tail: {:?}",
            &capped_out[capped_out.len().saturating_sub(120)..]
        );
        assert!(
            capped_out.ends_with("line(s) remaining]"),
            "unexpected tail: {:?}",
            &capped_out[capped_out.len().saturating_sub(120)..]
        );
    }

    #[test]
    fn globs_with_folders_choices_and_a_not_are_understood() {
        for (glob, name, allowed) in [
            ("*.pdf", "Lease.PDF", true),
            ("docs/**/*.md", "a.md", true),
            ("**/*.{pdf,txt}", "a.txt", true),
            ("*.{pdf,txt}", "a.rs", false),
            ("!*.log", "a.log", false),
            ("!*.log", "a.txt", true),
            ("{broken", "{broken", true),
        ] {
            assert_eq!(glob_allows(glob, name), allowed, "{glob} {name}");
        }
    }

    #[test]
    fn a_search_without_ripgrep_knows_patterns_too() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.txt"),
            "Cordless drill\nÜber uns\nmain(x)\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("raw.pdf"), "%PDF-1.4\ndrill\n").unwrap();
        let hits = |pattern: &str, ignore_case: bool| {
            let matcher = LineMatcher::new(pattern, ignore_case).unwrap();
            walk_content_matching(dir.path(), &matcher, None, 120)
        };
        let [drill] = hits(r"saw|dr\w+l$", false).try_into().unwrap();
        assert!(drill.ends_with("a.txt:1:Cordless drill"));
        assert_eq!(hits("DRILL", false).len(), 0);
        assert_eq!(hits("DRILL", true).len(), 1);
        assert_eq!(hits("über", true).len(), 1);
        // Not a pattern: taken as it stands.
        assert_eq!(hits("main(", false).len(), 1);
    }
}
