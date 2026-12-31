use serde_json::{json, Map, Value};

use super::profile::{ModelFamily, ModelProfile};
use crate::{ChatMessage, ToolCall};

pub fn normalize_arguments_string(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "{}".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Convert Modesty's parsed `ToolCall` slice into standard OpenAI `tool_calls` JSON array:
/// `[{"id": "...", "type": "function", "function": {"name": "...", "arguments": "..."}}]`.
/// Preserves optional `extra_content` (e.g. Gemini `google.thought_signature`) when present.
pub fn tool_calls_to_openai_value(calls: &[ToolCall]) -> Value {
    let arr: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(idx, tc)| {
            let id = if tc.id.trim().is_empty() {
                format!("synthetic_call_{idx}")
            } else {
                tc.id.trim().to_string()
            };
            let mut obj = Map::new();
            obj.insert("id".to_string(), Value::String(id));
            obj.insert("type".to_string(), Value::String("function".to_string()));
            obj.insert(
                "function".to_string(),
                json!({
                    "name": tc.name,
                    "arguments": normalize_arguments_string(&tc.arguments),
                }),
            );
            if let Some(extra) = &tc.extra_content {
                obj.insert("extra_content".to_string(), extra.clone());
            }
            Value::Object(obj)
        })
        .collect();
    Value::Array(arr)
}

/// Normalize an existing `assistant.tool_calls` JSON value (supporting both Modesty's legacy
/// flat `{id, name, arguments}` rows in SQLite and standard OpenAI `{id, type, function}` rows)
/// into strict OpenAI wire format.
pub fn normalize_tool_calls_array(raw: &Value, preserve_extra_content: bool) -> Option<Value> {
    let items = raw.as_array()?;
    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("synthetic_call_{idx}"));

        let fn_obj = obj.get("function").and_then(|v| v.as_object());
        let name = fn_obj
            .and_then(|f| f.get("name"))
            .and_then(|v| v.as_str())
            .or_else(|| obj.get("name").and_then(|v| v.as_str()))
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let raw_args = fn_obj
            .and_then(|f| f.get("arguments"))
            .or_else(|| obj.get("arguments"));
        let args_str = match raw_args {
            Some(Value::String(s)) => normalize_arguments_string(s),
            Some(Value::Null) | None => "{}".to_string(),
            Some(other) => other.to_string(),
        };

        let mut norm = Map::new();
        norm.insert("id".to_string(), Value::String(id));
        norm.insert("type".to_string(), Value::String("function".to_string()));
        norm.insert(
            "function".to_string(),
            json!({
                "name": name,
                "arguments": args_str,
            }),
        );
        // Preserve provider-supplied `extra_content` verbatim when targeting Gemini without
        // ever copying a signature from call 0 onto unsigned sibling calls (MOD-50 Correction 5).
        if preserve_extra_content {
            if let Some(extra) = obj.get("extra_content") {
                norm.insert("extra_content".to_string(), extra.clone());
            } else if let Some(sig) = obj.get("thought_signature") {
                norm.insert(
                    "extra_content".to_string(),
                    json!({ "google": { "thought_signature": sig } }),
                );
            }
        }
        out.push(Value::Object(norm));
    }
    if out.is_empty() {
        None
    } else {
        Some(Value::Array(out))
    }
}

/// Convert `ChatMessage` history into provider-adapted OpenAI JSON messages for cloud and
/// local non-TIR models.
pub fn adapt_messages_for_profile(messages: &[ChatMessage], profile: &ModelProfile) -> Vec<Value> {
    let preserve_extra = profile.family == ModelFamily::Gemini;
    let include_tool_name = profile.include_tool_message_name();
    let merge_users = profile.should_merge_consecutive_users();

    let mut out: Vec<Value> = Vec::with_capacity(messages.len());

    for msg in messages {
        let role = msg.role.as_str();
        let has_images = msg.images.as_ref().is_some_and(|v| !v.is_empty());

        if role == "assistant" {
            let norm_tc = msg
                .tool_calls
                .as_ref()
                .and_then(|v| normalize_tool_calls_array(v, preserve_extra));
            if norm_tc.is_none() && msg.content.trim().is_empty() && !has_images {
                // Skip completely empty assistant turns (Anthropic/Gemini reject empty text blocks).
                continue;
            }
            // Merge consecutive text-only assistant turns for strict-alternation families
            // (Anthropic / Gemini) so interrupted/replayed histories never trigger HTTP 400.
            if merge_users && norm_tc.is_none() && !has_images {
                if let Some(prev) = out.last_mut() {
                    let prev_is_plain_assistant = prev.get("role").and_then(|v| v.as_str())
                        == Some("assistant")
                        && prev.get("tool_calls").is_none()
                        && prev.get("content").is_some_and(Value::is_string);
                    if prev_is_plain_assistant {
                        if let Some(prev_text) = prev
                            .get_mut("content")
                            .and_then(|v| v.as_str().map(str::to_string))
                        {
                            let merged = if prev_text.is_empty() {
                                msg.content.clone()
                            } else if msg.content.is_empty() {
                                prev_text
                            } else {
                                format!("{prev_text}\n\n{}", msg.content)
                            };
                            prev["content"] = Value::String(merged);
                            continue;
                        }
                    }
                }
            }
            let mut obj = Map::new();
            obj.insert("role".to_string(), Value::String("assistant".to_string()));
            if norm_tc.is_some() && msg.content.trim().is_empty() && !has_images {
                obj.insert("content".to_string(), Value::Null);
            } else {
                obj.insert("content".to_string(), serialize_message_content(msg));
            }
            if let Some(tc) = norm_tc {
                obj.insert("tool_calls".to_string(), tc);
            }
            // Strip Basalt-only `reasoning_content` for cloud providers, while preserving
            // in-turn reasoning on local OpenAI-compatible servers (e.g. Barbatos with
            // `tir_mode="off"`) so multi-round tool loops keep warm KV prefix continuity.
            if !profile.is_cloud {
                if let Some(ref rc) = msg.reasoning_content {
                    if !rc.is_empty() {
                        obj.insert("reasoning_content".to_string(), Value::String(rc.clone()));
                    }
                }
            }
            out.push(Value::Object(obj));
            continue;
        }

        if role == "tool" {
            let mut obj = Map::new();
            obj.insert("role".to_string(), Value::String("tool".to_string()));
            if msg.images.as_ref().is_some_and(|v| !v.is_empty()) {
                obj.insert("content".to_string(), serialize_message_content(msg));
            } else {
                let content = if msg.content.is_empty() {
                    "(empty tool output)".to_string()
                } else {
                    msg.content.clone()
                };
                obj.insert("content".to_string(), Value::String(content));
            }
            if let Some(cid) = msg
                .tool_call_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                obj.insert("tool_call_id".to_string(), Value::String(cid.to_string()));
            }
            if include_tool_name {
                if let Some(name) = msg.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    obj.insert("name".to_string(), Value::String(name.to_string()));
                }
            }
            out.push(Value::Object(obj));
            continue;
        }

        if role == "user" && merge_users {
            if let Some(prev) = out.last_mut() {
                if prev.get("role").and_then(|v| v.as_str()) == Some("user") {
                    merge_user_message_into(prev, msg);
                    continue;
                }
            }
        }

        let mut obj = Map::new();
        obj.insert("role".to_string(), Value::String(msg.role.clone()));
        obj.insert("content".to_string(), serialize_message_content(msg));
        out.push(Value::Object(obj));
    }

    out
}

fn serialize_message_content(msg: &ChatMessage) -> Value {
    match &msg.images {
        Some(imgs) if !imgs.is_empty() => {
            let mut parts = Vec::with_capacity(imgs.len() + 1);
            // Anthropic rejects empty `{type: "text", text: ""}` content blocks with HTTP 400.
            if !msg.content.trim().is_empty() {
                parts.push(json!({"type": "text", "text": msg.content}));
            }
            for url in imgs {
                parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
            }
            Value::Array(parts)
        }
        _ => Value::String(msg.content.clone()),
    }
}

fn merge_user_message_into(prev: &mut Value, next: &ChatMessage) {
    let Some(prev_obj) = prev.as_object_mut() else {
        return;
    };
    let next_has_images = next.images.as_ref().is_some_and(|v| !v.is_empty());
    let prev_content = prev_obj.get_mut("content");

    match (prev_content, next_has_images) {
        (Some(Value::String(prev_text)), false) => {
            if !prev_text.is_empty() && !next.content.is_empty() {
                prev_text.push_str("\n\n");
            }
            prev_text.push_str(&next.content);
        }
        (Some(Value::Array(parts)), _) => {
            if !next.content.is_empty() {
                parts.push(json!({"type": "text", "text": next.content}));
            }
            if let Some(imgs) = &next.images {
                for url in imgs {
                    parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
                }
            }
        }
        (Some(Value::String(prev_text)), true) => {
            let mut parts = Vec::new();
            let combined_text = if prev_text.is_empty() {
                next.content.clone()
            } else if next.content.is_empty() {
                prev_text.clone()
            } else {
                format!("{prev_text}\n\n{}", next.content)
            };
            parts.push(json!({"type": "text", "text": combined_text}));
            if let Some(imgs) = &next.images {
                for url in imgs {
                    parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
                }
            }
            prev_obj.insert("content".to_string(), Value::Array(parts));
        }
        _ => {
            prev_obj.insert("content".to_string(), serialize_message_content(next));
        }
    }
}

/// Read-only `list_dir` tool schema exposed to cloud and local non-TIR models as an ergonomic
/// outer counterpart to Basalt TIR's `fs_inspect(op="ls")`.
pub fn list_dir_tool_spec() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "list_dir",
            "description": "List files and directories inside a workspace path (read-only, respects scope confinement).",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Directory path (relative to workspace or absolute, default '.')"},
                    "max_depth": {"type": "integer", "description": "Max directory recursion depth (1-4, default 2)"},
                    "show_hidden": {"type": "boolean", "description": "Include dotfiles/hidden entries (default false)"}
                }
            }
        }
    })
}

/// Adapt OpenAI tool declarations for the active `ModelProfile`:
/// - For `BasaltTir`: preserves tools unchanged (zero KV prefix churn).
/// - For cloud & local non-TIR models:
///   - Rewrites Basalt-TIR-specific descriptions to accurate outer-tool descriptions.
///   - Adds `list_dir` if not already present (unless filtered out for subagents that disallow it).
///   - Sanitizes every tool's `parameters` JSON Schema for strict OpenAI/Anthropic/Gemini compliance.
pub fn adapt_tools_for_profile(
    tools: &[Value],
    profile: &ModelProfile,
    include_list_dir: bool,
) -> Vec<Value> {
    if profile.is_tir {
        return tools.to_vec();
    }

    let gemini_mode = profile.needs_gemini_schema();
    let mut out = Vec::with_capacity(tools.len() + usize::from(include_list_dir));
    let mut has_list_dir = false;

    for spec in tools {
        let mut cloned = spec.clone();
        if let Some(name) = cloned
            .pointer("/function/name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
        {
            if name == "list_dir" {
                has_list_dir = true;
            }
            rewrite_non_tir_tool_description(&name, &mut cloned);
        }
        sanitize_tool_spec_schema(&mut cloned, gemini_mode);
        out.push(cloned);
    }

    if include_list_dir && !has_list_dir {
        let mut ld = list_dir_tool_spec();
        sanitize_tool_spec_schema(&mut ld, gemini_mode);
        out.push(ld);
    }

    out
}

/// Returns true if a tool should be kept in Freehand / minimal harness mode.
///
/// Minimal mode keeps clean general primitives + Modesty's real safety/delivery/integration
/// boundaries while collapsing redundant read/search/diff helpers (`read_file`, `search_files`,
/// `list_dir`, `apply_verified_diff`, `session_stats`) that a frontier model handles directly
/// through `terminal` and its visible turn meter.
pub fn is_minimal_mode_allowed_tool(name: &str) -> bool {
    name.starts_with("mcp__")
        || crate::BuiltinTool::from_name(name).is_some_and(|tool| tool.meta().minimal_mode_allowed)
}

/// Adapt tools for Freehand / minimal harness mode on non-TIR models:
/// - Omits `list_dir` and filters out redundant overlapping read/search/diff tools (`read_file`,
///   `search_files`, `apply_verified_diff`, `session_stats`).
/// - Applies non-TIR descriptions and provider schema sanitization to all remaining tools.
pub fn adapt_tools_for_profile_minimal(tools: &[Value], profile: &ModelProfile) -> Vec<Value> {
    if profile.is_tir {
        return tools.to_vec();
    }
    let adapted = adapt_tools_for_profile(tools, profile, false);
    adapted
        .into_iter()
        .filter(|spec| {
            spec.pointer("/function/name")
                .and_then(|v| v.as_str())
                .is_none_or(is_minimal_mode_allowed_tool)
        })
        .collect()
}

fn has_callable_tool(callable_tool_names: &[&str], name: &str) -> bool {
    callable_tool_names.contains(&name)
}

fn has_any_mcp_callable(callable_tool_names: &[&str]) -> bool {
    has_callable_tool(callable_tool_names, "mcp_plugin")
        || callable_tool_names.iter().any(|t| t.starts_with("mcp__"))
}

fn default_minimal_tools_for_profile(profile: &ModelProfile) -> &'static [&'static str] {
    if profile.is_tir {
        &[
            "read_file",
            "search_files",
            "edit_file",
            "write_file",
            "terminal",
            "sys_probe",
            "file_attach",
            "web_search",
            "web_fetch",
            "memory_update",
            "hindsight_recall",
            "load_skill",
            "ask_user",
            "describe_tool",
        ]
    } else {
        &[
            "edit_file",
            "write_file",
            "terminal",
            "file_attach",
            "web_search",
            "web_fetch",
            "memory_update",
            "hindsight_recall",
            "load_skill",
            "ask_user",
            "describe_tool",
        ]
    }
}

fn default_standard_tools_for_profile(profile: &ModelProfile) -> &'static [&'static str] {
    if profile.is_tir {
        &[
            "read_file",
            "search_files",
            "edit_file",
            "write_file",
            "terminal",
            "sys_probe",
            "file_attach",
            "web_search",
            "web_fetch",
            "memory_update",
            "hindsight_recall",
            "load_skill",
            "ask_user",
            "describe_tool",
        ]
    } else {
        &[
            "read_file",
            "search_files",
            "list_dir",
            "edit_file",
            "write_file",
            "terminal",
            "file_attach",
            "web_search",
            "web_fetch",
            "memory_update",
            "hindsight_recall",
            "load_skill",
            "ask_user",
            "describe_tool",
        ]
    }
}

/// Short, purely descriptive Freehand-style runtime prompt lead for frontier models.
/// Avoids local TIR rules, prescriptive step-by-step workflows, and unadvertised deferred tools
/// while keeping Modesty's real environment description and safety/delivery contracts clear.
pub fn minimal_frontier_system_lead(profile: &ModelProfile) -> String {
    minimal_frontier_system_lead_for_tools(profile, default_minimal_tools_for_profile(profile))
}

/// One-line recall-first rule for TIR profiles, used by the short system leads (lean and
/// minimal). `kb_recall` runs inside the engine's streaming turn, so asking for it up front
/// costs one in-loop hop instead of an outer tool round after a first thinking pass.
pub const TIR_RECALL_FIRST_RULE_LEAN: &str =
    "If the user refers to earlier work, call `kb_recall` (`source=\"all\"`) first; otherwise skip it.";

/// Callable-tool-aware variant of [`minimal_frontier_system_lead`]. Only names tools that are
/// present in `callable_tool_names` (or in-GPU TIR tools when `profile.is_tir == true`), plus
/// at most one crisp line mentioning `describe_tool` when `"describe_tool"` is callable.
pub fn minimal_frontier_system_lead_for_tools(
    profile: &ModelProfile,
    callable_tool_names: &[&str],
) -> String {
    let model_label = if profile.raw_model.trim().is_empty() {
        "a frontier model"
    } else {
        profile.raw_model.trim()
    };
    let has = |name: &str| has_callable_tool(callable_tool_names, name);

    let mut lines: Vec<String> = vec![format!(
        "You are Modesty, a self-modifiable Rust agent harness running on `{model_label}` in minimal (Freehand) mode.\nRuntime:"
    )];

    if profile.is_tir {
        let mut read_tools = vec![
            "`fs_inspect`",
            "`python_calc`",
            "`sandbox_shell`",
            "`sandbox_test`",
            "`sandbox_diff`",
            "`kb_recall`",
        ];
        for candidate in ["sys_probe", "read_file", "search_files", "hindsight_recall"] {
            if has(candidate) {
                read_tools.push(match candidate {
                    "sys_probe" => "`sys_probe`",
                    "read_file" => "`read_file`",
                    "search_files" => "`search_files`",
                    "hindsight_recall" => "`hindsight_recall`",
                    _ => unreachable!(),
                });
            }
        }
        let mut edit_parts: Vec<&str> = Vec::new();
        if has("edit_file") {
            edit_parts.push("`edit_file`");
        }
        if has("write_file") {
            edit_parts.push("`write_file`");
        }
        let mut exec_parts: Vec<String> = Vec::new();
        if !edit_parts.is_empty() {
            exec_parts.push(format!("use {} for clean edits", edit_parts.join(" / ")));
        }
        if has("terminal") {
            exec_parts.push(
                "`terminal` (with optional `timeout_secs` up to 1800s) for builds/git/mutating commands"
                    .to_string(),
            );
        }
        if has("bg_task") {
            exec_parts.push("`bg_task` for detached long-running processes".to_string());
        }
        let tail = if exec_parts.is_empty() {
            String::new()
        } else {
            format!("; {}", exec_parts.join(", "))
        };
        lines.push(format!(
            "- Prefer native in-GPU TIR or structured read tools ({}) for file reads, code search, math, and read-only checks instead of shelling out{tail}.",
            read_tools.join(", ")
        ));
        lines.push(format!("- {TIR_RECALL_FIRST_RULE_LEAN}"));
    } else {
        let mut clauses: Vec<String> = Vec::new();
        if has("terminal") {
            clauses.push(
                "Use `terminal` (with optional `timeout_secs` up to 1800s) for inspecting files, searching, git, tests, and builds".to_string(),
            );
        }
        let mut inspect_tools: Vec<&str> = Vec::new();
        for (name, formatted) in [
            ("read_file", "`read_file`"),
            ("search_files", "`search_files`"),
            ("list_dir", "`list_dir`"),
            ("sys_probe", "`sys_probe`"),
        ] {
            if has(name) {
                inspect_tools.push(formatted);
            }
        }
        if !inspect_tools.is_empty() {
            clauses.push(format!(
                "use {} for targeted workspace reads/checks",
                inspect_tools.join(" / ")
            ));
        }
        let mut edit_tools: Vec<&str> = Vec::new();
        if has("edit_file") {
            edit_tools.push("`edit_file`");
        }
        if has("write_file") {
            edit_tools.push("`write_file`");
        }
        if !edit_tools.is_empty() {
            clauses.push(format!(
                "use {} for clean file edits",
                edit_tools.join(" / ")
            ));
        }
        if has("bg_task") {
            clauses.push("use `bg_task` for detached long-running processes".to_string());
        }
        if !clauses.is_empty() {
            lines.push(format!("- {}.", clauses.join("; ")));
        }
    }

    lines.push(
        "- A message that starts with `[Automatic note from the program` is not from the user. Never answer it; use what it says and carry on with the user's request.".to_string(),
    );

    let mut delivery_clauses: Vec<String> = Vec::new();
    if has("file_attach") {
        delivery_clauses.push(
            "Deliver user-facing files/pages via `file_attach` (never paste raw `/api/file` or localhost links).".to_string(),
        );
    }
    match (has("web_search"), has("web_fetch")) {
        (true, true) => {
            delivery_clauses.push(
                "Use `web_search`/`web_fetch` for external facts when allowed by the active scope."
                    .to_string(),
            );
        }
        (true, false) => {
            delivery_clauses.push(
                "Use `web_search` for external facts when allowed by the active scope.".to_string(),
            );
        }
        (false, true) => {
            delivery_clauses.push(
                "Use `web_fetch` for external facts when allowed by the active scope.".to_string(),
            );
        }
        (false, false) => {}
    }
    if !delivery_clauses.is_empty() {
        lines.push(format!("- {}", delivery_clauses.join(" ")));
    }

    if has("self_rebuild") {
        lines.push(
            "- To change your own harness or engine, load the skill `self-evolve`; a checked change goes live with `self_rebuild`. Never weaken hard-deny safety patterns, secret redaction, or audit triggers.".to_string(),
        );
    } else {
        lines.push(
            "- Respect active scope confinement, hard-deny safety patterns, secret redaction, and approval boundaries. Flag high-stakes tax, legal, financial, or clinical deliverables for qualified human review.".to_string(),
        );
    }

    let mut active_optional: Vec<String> = Vec::new();
    for candidate in [
        "memory_update",
        "hindsight_recall",
        "load_skill",
        "ask_user",
        "subagent",
        "job",
        "tailscale_site",
        "hindsight_retain",
        "hindsight_reflect",
        "hindsight_thoughts",
        "session_stats",
        "body_state",
        "apply_verified_diff",
        "search_session",
        "read_session",
        "other_work",
        "project",
        "peer_list",
        "peer_message",
        "plan_set",
        "plan_step",
        "goal_update",
        "loop_track",
    ] {
        if has(candidate) {
            active_optional.push(format!("`{candidate}`"));
        }
    }
    if has_any_mcp_callable(callable_tool_names) {
        if has("mcp_plugin") {
            active_optional.push("`mcp_plugin`".to_string());
        }
        for name in callable_tool_names {
            if name.starts_with("mcp__") {
                active_optional.push(format!("`{name}`"));
            }
        }
    }
    if !active_optional.is_empty() {
        lines.push(format!("- Also callable: {}.", active_optional.join(", ")));
    }

    if has("describe_tool") {
        lines.push(
            "- Call `describe_tool` for on-demand schemas of deferred built-in tools.".to_string(),
        );
    }

    lines.join("\n")
}

fn rewrite_non_tir_tool_description(name: &str, spec: &mut Value) {
    let Some(func) = spec.get_mut("function").and_then(|v| v.as_object_mut()) else {
        return;
    };
    let replacement = match name {
        "read_file" => Some(
            "Read a text file or a PDF, whole or by line range (returns 1-based numbered lines).",
        ),
        "search_files" => Some(
            "Search files, also inside PDFs, by regex pattern (`target='content'`) or filename glob (`target='files'`).",
        ),
        "terminal" => Some(
            "Run a shell command in the workspace (git, tests, builds, scripts, inspection). Batch related read-only checks into one command where sensible. To wait for something, poll it so the call returns when it is ready (`timeout 120 bash -c 'until <check>; do sleep 1; done'`) instead of a fixed `sleep`. For recursive text search use `rg` on named folders, not `grep -r` over the home folder.",
        ),
        "apply_verified_diff" => Some(
            "Apply a unified diff atomically to the workspace (with automatic backup and rollback on error).",
        ),
        "subagent" => Some(
            "Delegate focused subtasks to concurrent specialist subagents and inspect or steer them live. When a task splits into independent pieces, spawn one per piece with wait=false, then wait on them, instead of doing the pieces one by one. Actions: spawn, wait, list, inspect, steer, pause, resume, stop, kill.",
        ),
        "job" => Some(
            "Create and manage durable jobs: multi-step work journaled in jobs.db that resumes after a crash, restart or reboot. Use one for work you expect to take more than about ten minutes or many steps, instead of one long turn. Typical use: create (goal + steps), then start, then status. Each step needs only an `action` such as {\"kind\":\"shell\",\"command\":\"...\"}, {\"kind\":\"write_file\",\"path\":\"...\",\"content\":\"...\"} or {\"kind\":\"agent_milestone\",\"prompt\":\"...\"}. Actions: create, start, resume, list, status, reports, narrative, narrate, amend, control. Approvals and verification need a person.",
        ),
        "session_stats" => Some(
            "Inspect verified telemetry from rsi.db for this session (default) or recent sessions: outer harness tool counts, KV cache hit rates, context occupancy (context_tokens / peak_prompt_tokens), and decode tok/s. Always call this when asked about tool usage counts, context usage, or speed telemetry instead of guessing from memory.",
        ),
        _ => None,
    };
    if let Some(desc) = replacement {
        func.insert("description".to_string(), Value::String(desc.to_string()));
    }
    if name == "apply_verified_diff" {
        if let Some(vb) = func
            .get_mut("parameters")
            .and_then(|p| p.get_mut("properties"))
            .and_then(|p| p.get_mut("verified_badge"))
            .and_then(|v| v.as_object_mut())
        {
            vb.insert(
                "description".to_string(),
                Value::String(
                    "Optional boolean; Modesty verifies test status automatically at runtime."
                        .to_string(),
                ),
            );
        }
    }
}

/// Sanitize a single OpenAI tool declaration's `function.parameters` schema.
pub fn sanitize_tool_spec_schema(spec: &mut Value, gemini_strict: bool) {
    let Some(func) = spec.get_mut("function").and_then(|v| v.as_object_mut()) else {
        return;
    };
    let params = func
        .entry("parameters".to_string())
        .or_insert_with(|| json!({"type": "object", "properties": {}}));
    *params = sanitize_schema_node(params, gemini_strict, true);
}

fn sanitize_schema_node(node: &Value, gemini_strict: bool, is_root: bool) -> Value {
    let Some(map) = node.as_object() else {
        return if is_root {
            json!({"type": "object", "properties": {}})
        } else {
            node.clone()
        };
    };

    // Collapse nullable anyOf / oneOf in Gemini mode (e.g. `anyOf: [{type: "string"}, {type: "null"}]`).
    if gemini_strict {
        for union_key in ["anyOf", "oneOf"] {
            if let Some(Value::Array(variants)) = map.get(union_key) {
                let non_null: Vec<&Value> = variants
                    .iter()
                    .filter(|v| v.get("type").and_then(|t| t.as_str()) != Some("null"))
                    .collect();
                if let Some(first) = non_null.first() {
                    let mut collapsed = sanitize_schema_node(first, true, is_root);
                    if let (Some(c_obj), Some(desc)) = (
                        collapsed.as_object_mut(),
                        map.get("description").and_then(|d| d.as_str()),
                    ) {
                        c_obj
                            .entry("description".to_string())
                            .or_insert_with(|| Value::String(desc.to_string()));
                    }
                    return collapsed;
                }
            }
        }
    }

    let mut out = Map::with_capacity(map.len());
    for (k, v) in map {
        if matches!(k.as_str(), "$schema" | "$id" | "$comment") {
            continue;
        }
        if gemini_strict
            && matches!(
                k.as_str(),
                "additionalProperties"
                    | "default"
                    | "examples"
                    | "title"
                    | "$defs"
                    | "definitions"
                    | "const"
                    | "exclusiveMinimum"
                    | "exclusiveMaximum"
                    | "propertyNames"
                    | "patternProperties"
                    | "minItems"
                    | "maxItems"
                    | "uniqueItems"
                    | "anyOf"
                    | "oneOf"
                    | "allOf"
                    | "not"
                    | "format"
            )
        {
            continue;
        }

        if k == "type" {
            if let Value::Array(types) = v {
                // Convert `["string", "null"]` -> `"string"` for strict providers.
                let first_non_null = types
                    .iter()
                    .filter_map(|t| t.as_str())
                    .find(|t| *t != "null")
                    .unwrap_or("string");
                out.insert(k.clone(), Value::String(first_non_null.to_string()));
                continue;
            }
            out.insert(k.clone(), v.clone());
            continue;
        }

        if k == "properties" {
            if let Value::Object(props) = v {
                let mut clean_props = Map::with_capacity(props.len());
                for (pk, pv) in props {
                    clean_props.insert(pk.clone(), sanitize_schema_node(pv, gemini_strict, false));
                }
                out.insert(k.clone(), Value::Object(clean_props));
                continue;
            }
        }

        if k == "items" {
            out.insert(k.clone(), sanitize_schema_node(v, gemini_strict, false));
            continue;
        }

        out.insert(k.clone(), v.clone());
    }

    // Ensure root parameters object always declares `type: "object"` and `properties`.
    if is_root {
        out.entry("type".to_string())
            .or_insert_with(|| Value::String("object".to_string()));
        out.entry("properties".to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }

    if out.get("type").and_then(|v| v.as_str()) == Some("array") && !out.contains_key("items") {
        out.insert("items".to_string(), json!({"type": "object"}));
    }

    // Gemini rejects `object` parameters with an empty or missing `properties` map when a tool
    // declares an object field without sub-properties (e.g. generic `arguments: {"type": "object"}`).
    // Keep `properties` valid on root and preserve non-empty nested objects; for Gemini, coerce
    // schema-less nested `object` nodes (`type: "object"` with no `properties`) to `string` only
    // when they aren't root? No — keep `type: "object"` (which Gemini OpenAI-compat accepts on
    // `mcp_plugin.arguments` / `job.steps`), and ensure nested `object` never carries invalid keys.
    if gemini_strict {
        if let Some(Value::Array(vals)) = out.get_mut("enum") {
            // Gemini requires enum values to be strings.
            let mut stringified = Vec::with_capacity(vals.len());
            for v in vals.iter() {
                match v {
                    Value::String(s) => stringified.push(Value::String(s.clone())),
                    Value::Number(n) => stringified.push(Value::String(n.to_string())),
                    Value::Bool(b) => stringified.push(Value::String(b.to_string())),
                    _ => {}
                }
            }
            if stringified.is_empty() {
                out.remove("enum");
            } else {
                *vals = stringified;
                out.insert("type".to_string(), Value::String("string".to_string()));
            }
        }
    }

    // Ensure `required` only lists properties that actually exist, and drop empty `required: []`.
    if let Some(Value::Array(req)) = out.get("required").cloned() {
        let props_map = out.get("properties").and_then(|v| v.as_object());
        let filtered: Vec<Value> = req
            .into_iter()
            .filter(|r| {
                r.as_str()
                    .is_some_and(|name| props_map.is_none_or(|pm| pm.contains_key(name)))
            })
            .collect();
        if filtered.is_empty() {
            out.remove("required");
        } else {
            out.insert("required".to_string(), Value::Array(filtered));
        }
    }

    // In Gemini mode, if an object node has neither `type` nor `properties`, default to string.
    if gemini_strict && !out.contains_key("type") {
        if out.contains_key("properties") {
            out.insert("type".to_string(), Value::String("object".to_string()));
        } else if out.contains_key("items") {
            out.insert("type".to_string(), Value::String("array".to_string()));
        } else {
            // Covers `enum` as well as untyped schema nodes; Gemini requires an explicit `type`.
            out.insert("type".to_string(), Value::String("string".to_string()));
        }
    }

    Value::Object(out)
}

const TIR_ONLY_TOOL_NAMES: &[&str] = &[
    "fs_inspect",
    "sandbox_shell",
    "sandbox_test",
    "sandbox_diff",
    "sandbox_patch",
    "python_calc",
    "kb_recall",
    "fork_think",
];

const BUILTIN_TOOL_NAMES_FOR_SCRUB: &[&str] = &[
    "read_file",
    "search_files",
    "list_dir",
    "edit_file",
    "write_file",
    "terminal",
    "sys_probe",
    "self_rebuild",
    "file_attach",
    "web_search",
    "web_fetch",
    "plan_set",
    "plan_step",
    "goal_update",
    "loop_track",
    "session_stats",
    "body_state",
    "search_session",
    "read_session",
    "other_work",
    "project",
    "project_note",
    "memory_update",
    "hindsight_recall",
    "hindsight_retain",
    "hindsight_reflect",
    "hindsight_thoughts",
    "subagent",
    "bg_task",
    "job",
    "load_skill",
    "ask_user",
    "mcp_plugin",
    "peer_list",
    "peer_message",
    "tailscale_site",
    "apply_verified_diff",
    "describe_tool",
];

fn scrub_unadvertised_self_rebuild(text: &str) -> String {
    text.replace(
        "Apply clean edits and run `self_rebuild` (tests, release build, checkpoint commit, health-checked restart with rollback). ",
        "",
    )
    .replace(" and run `self_rebuild`", "")
    .replace(" and call `self_rebuild`", "")
    .replace(" and run self_rebuild", "")
    .replace(" and call self_rebuild", "")
}

fn is_mcp_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn collect_uncallable_tools(
    text: &str,
    profile: &ModelProfile,
    callable_tool_names: &[&str],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push_unique = |s: &str| {
        if !out.iter().any(|existing| existing == s) {
            out.push(s.to_string());
        }
    };
    if !profile.is_tir {
        for name in TIR_ONLY_TOOL_NAMES {
            push_unique(name);
        }
    }
    for name in BUILTIN_TOOL_NAMES_FOR_SCRUB {
        if !has_callable_tool(callable_tool_names, name) {
            push_unique(name);
        }
    }
    // Scan any `mcp__*` identifiers referenced in `text` (including wildcards like `mcp__fleet__*`).
    let bytes = text.as_bytes();
    for (i, _) in text.match_indices("mcp__") {
        let prev_ok = i == 0 || !is_mcp_ident_char(bytes[i - 1]);
        if !prev_ok {
            continue;
        }
        let mut end = i + 5;
        while end < bytes.len() && is_mcp_ident_char(bytes[end]) {
            end += 1;
        }
        if end < bytes.len() && bytes[end] == b'*' {
            end += 1;
        }
        let token = &text[i..end];
        if token.len() > 5 {
            let is_callable = if let Some(prefix) = token.strip_suffix('*') {
                callable_tool_names.iter().any(|c| c.starts_with(prefix))
            } else {
                has_callable_tool(callable_tool_names, token)
            };
            if !is_callable {
                push_unique(token);
            }
        }
    }
    out
}

fn contains_tool_ident(haystack: &str, tool: &str) -> bool {
    if tool == "job" {
        return haystack.contains("`job`") || haystack.contains("job(");
    }
    let bytes = haystack.as_bytes();
    for (idx, _) in haystack.match_indices(tool) {
        let prev_ok = if idx == 0 {
            true
        } else {
            let prev = bytes[idx - 1];
            !prev.is_ascii_alphanumeric() && prev != b'_' && prev != b'-'
        };
        let end = idx + tool.len();
        let after_ok = if end >= bytes.len() {
            true
        } else {
            let next = bytes[end];
            !next.is_ascii_alphanumeric() && next != b'_' && next != b'-'
        };
        if prev_ok && after_ok {
            return true;
        }
    }
    false
}

fn strip_uncallable_from_inline_lists(text: &str, uncallable: &[String], is_tir: bool) -> String {
    let mut out = text.to_string();
    if !is_tir {
        out = out
            .replace(" run in-GPU in <15ms", "")
            .replace(" in-GPU in <15ms", "")
            .replace(" (in-GPU)", "")
            .replace(" in-GPU", "");
    }
    for t in uncallable {
        for pat in [
            format!("`{t}`, "),
            format!(", `{t}`"),
            format!("`{t}` / "),
            format!(" / `{t}`"),
            format!("`{t}` or "),
            format!(" or `{t}`"),
            format!("`{t}` and "),
            format!(" and `{t}`"),
        ] {
            out = out.replace(&pat, "");
        }
        if !matches!(t.as_str(), "job" | "subagent" | "terminal") {
            for pat in [
                format!("({t}, "),
                format!(", {t})"),
                format!("({t} / "),
                format!(" / {t})"),
            ] {
                let replacement = if pat.starts_with('(') {
                    "("
                } else if pat.ends_with(')') {
                    ")"
                } else {
                    ""
                };
                out = out.replace(&pat, replacement);
            }
        }
    }
    out = out.replace(" ()", "").replace("()", "");
    out
}

fn split_sentences_preserving_lists(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let trimmed_start = line.len() - line.trim_start().len();
    let numbered_prefix_end = {
        let mut idx = trimmed_start;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx > trimmed_start
            && idx + 1 < bytes.len()
            && bytes[idx] == b'.'
            && bytes[idx + 1] == b' '
        {
            Some(idx)
        } else {
            None
        }
    };

    let mut sentences = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        let b = bytes[i];
        if (b == b'.' || b == b'!' || b == b'?') && bytes[i + 1] == b' ' {
            if Some(i) == numbered_prefix_end {
                i += 1;
                continue;
            }
            let next_non_space = line[i + 2..].chars().next();
            let starts_sentence = next_non_space
                .is_some_and(|c| c.is_ascii_uppercase() || c == '`' || c == '(' || c == '[');
            if starts_sentence {
                let slice = line[start..=i].trim();
                if !slice.is_empty() {
                    sentences.push(slice);
                }
                start = i + 2;
                while start < bytes.len() && bytes[start] == b' ' {
                    start += 1;
                }
                i = start;
                continue;
            }
        }
        i += 1;
    }
    if start < line.len() {
        let tail = line[start..].trim();
        if !tail.is_empty() {
            sentences.push(tail);
        }
    }
    sentences
}

fn sanitize_prompt_body_for_tools(
    text: &str,
    profile: &ModelProfile,
    callable_tool_names: &[&str],
) -> String {
    let mut working = if has_callable_tool(callable_tool_names, "self_rebuild") {
        text.to_string()
    } else {
        scrub_unadvertised_self_rebuild(text)
    };
    let uncallable = collect_uncallable_tools(&working, profile, callable_tool_names);
    if uncallable.is_empty() {
        return working;
    }
    working = strip_uncallable_from_inline_lists(&working, &uncallable, profile.is_tir);

    enum LineKind {
        Blank,
        Heading(String),
        Body(String),
    }

    let mut parsed: Vec<LineKind> = Vec::new();
    for raw_line in working.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            parsed.push(LineKind::Blank);
            continue;
        }
        if trimmed.starts_with('#') {
            if uncallable.iter().any(|t| contains_tool_ident(trimmed, t)) {
                continue;
            }
            parsed.push(LineKind::Heading(raw_line.trim_end().to_string()));
            continue;
        }

        let sentences = split_sentences_preserving_lists(raw_line);
        let mut kept: Vec<&str> = Vec::with_capacity(sentences.len());
        for s in sentences {
            if !uncallable.iter().any(|t| contains_tool_ident(s, t)) {
                kept.push(s);
            }
        }
        if kept.is_empty() {
            continue;
        }
        let joined = kept.join(" ");
        let leading_ws: String = raw_line.chars().take_while(|c| c.is_whitespace()).collect();
        parsed.push(LineKind::Body(format!("{leading_ws}{joined}")));
    }

    // Drop headings that have no body lines before the next heading or EOF,
    // and collapse consecutive blank lines.
    let mut final_lines: Vec<String> = Vec::with_capacity(parsed.len());
    for (idx, item) in parsed.iter().enumerate() {
        match item {
            LineKind::Heading(h) => {
                let has_body = parsed[idx + 1..]
                    .iter()
                    .take_while(|next| !matches!(next, LineKind::Heading(_)))
                    .any(|next| matches!(next, LineKind::Body(_)));
                if has_body {
                    final_lines.push(h.clone());
                }
            }
            LineKind::Body(b) => final_lines.push(b.clone()),
            LineKind::Blank => {
                if final_lines
                    .last()
                    .is_some_and(|prev| !prev.trim().is_empty())
                {
                    final_lines.push(String::new());
                }
            }
        }
    }
    while final_lines.last().is_some_and(|l| l.trim().is_empty()) {
        final_lines.pop();
    }
    final_lines.join("\n")
}

/// Adapt the base system prompt for cloud and local non-TIR models so they never think they
/// are `Inkling-2-Mini` on `Basalt TIR v4` or attempt to call unavailable in-GPU TIR tools,
/// while preserving custom harness sections (`FLEET ACCESS:`, `SELF-MODIFICATION:`,
/// `ATTACHMENTS:`, `WEB:`, `SHARING:`, `GOALS AND PLANS:`).
pub fn adapt_system_prompt_for_profile(base_prompt: &str, profile: &ModelProfile) -> String {
    adapt_system_prompt_for_profile_and_tools(
        base_prompt,
        profile,
        default_standard_tools_for_profile(profile),
    )
}

/// Callable-tool-aware variant of [`adapt_system_prompt_for_profile`]. Ensures the adapted
/// system prompt only names tools present in `callable_tool_names` (or in-GPU TIR tools when
/// `profile.is_tir == true`), plus at most one crisp line mentioning `describe_tool` when
/// `"describe_tool"` is callable.
pub fn adapt_system_prompt_for_profile_and_tools(
    base_prompt: &str,
    profile: &ModelProfile,
    callable_tool_names: &[&str],
) -> String {
    let has = |name: &str| has_callable_tool(callable_tool_names, name);

    if profile.is_tir {
        let model_label = profile.raw_model.trim();
        let mut out = base_prompt.to_string();
        if !model_label.is_empty() && !model_label.to_ascii_lowercase().contains("inkling") {
            let replaced = out
                .replace(
                    "running Inkling-2-Mini on",
                    &format!("running `{model_label}` on"),
                )
                .replace("Inkling-2-Mini", model_label);
            if replaced != out {
                out = replaced;
            } else if out.contains("running on local Barbatos") {
                out = out.replacen(
                    "running on local Barbatos",
                    &format!("running `{model_label}` on local Barbatos"),
                    1,
                );
            } else if out.contains("running on Barbatos Twin-Reactor") {
                out = out.replacen(
                    "running on Barbatos Twin-Reactor",
                    &format!("running `{model_label}` on Barbatos Twin-Reactor"),
                    1,
                );
            }
        }
        return sanitize_prompt_body_for_tools(&out, profile, callable_tool_names);
    }

    let model_label = if profile.raw_model.trim().is_empty() {
        "an external model"
    } else {
        profile.raw_model.trim()
    };

    let mut declared_outer: Vec<String> = Vec::with_capacity(callable_tool_names.len());
    for name in callable_tool_names {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed == "describe_tool" {
            continue;
        }
        let formatted = format!("`{trimmed}`");
        if !declared_outer.contains(&formatted) {
            declared_outer.push(formatted);
        }
    }
    let tools_clause = if declared_outer.is_empty() {
        "Use only your declared outer tools.".to_string()
    } else {
        format!(
            "Use your declared outer tools: {}.",
            declared_outer.join(", ")
        )
    };
    let edit_pref = match (has("edit_file"), has("write_file"), has("terminal")) {
        (true, true, true) => " Prefer `edit_file` (surgical search-and-replace) over `write_file` when modifying existing files, and batch related shell checks into one `terminal` call rather than firing many tiny sequential commands.",
        (true, true, false) => " Prefer `edit_file` (surgical search-and-replace) over `write_file` when modifying existing files.",
        (_, _, true) => " Batch related shell checks into one `terminal` call rather than firing many tiny sequential commands.",
        _ => "",
    };
    let describe_line = if has("describe_tool") {
        "\n- Call `describe_tool` for on-demand schemas of deferred built-in tools."
    } else {
        ""
    };

    let non_tir_lead = format!(
        "You are Modesty, a local-first Rust agent harness currently running on `{model_label}` in standard outer tool-calling mode (NOT Basalt TIR). \
{tools_clause}{edit_pref}{describe_line}"
    );

    let lower = base_prompt.to_ascii_lowercase();
    let mentions_tir = lower.contains("basalt tir")
        || lower.contains("in-gpu tir")
        || lower.contains("barbatos")
        || lower.contains("inkling-2-mini")
        || lower.contains("kernel_merge")
        || lower.contains("fs_inspect")
        || lower.contains("fork_think");

    if !mentions_tir {
        // User provided a custom non-TIR prompt (e.g. a persona): prepend a short runtime note
        // rather than overwriting their prompt, while stripping any uncallable tool mentions.
        let body = sanitize_prompt_body_for_tools(base_prompt.trim(), profile, callable_tool_names);
        if body.is_empty() {
            return non_tir_lead;
        }
        return format!(
            "[Active model: `{model_label}` -- standard outer tool-calling mode; use your declared tools.]\n\n{body}"
        );
    }

    // Preserve any non-TIR sections starting from the earliest harness directive marker
    // or markdown section heading (`## `) so personas like `coder` keep their Method/Reporting rules.
    const SECTION_MARKERS: &[&str] = &[
        "FLEET ACCESS:",
        "SELF-MODIFICATION:",
        "ATTACHMENTS & SHARING:",
        "ATTACHMENTS:",
        "WEB:",
        "SHARING:",
        "AUTHORITY & BOUNDARIES:",
        "GOALS AND PLANS:",
        "\n## ",
    ];
    let earliest_marker = SECTION_MARKERS
        .iter()
        .filter_map(|marker| base_prompt.find(marker))
        .min();

    if let Some(pos) = earliest_marker {
        let raw_tail = base_prompt[pos..].trim();
        if !raw_tail.is_empty() {
            let tail = sanitize_prompt_body_for_tools(raw_tail, profile, callable_tool_names);
            if !tail.is_empty() {
                return format!("{non_tir_lead}\n\n{tail}");
            }
        }
    }

    non_tir_lead
}
