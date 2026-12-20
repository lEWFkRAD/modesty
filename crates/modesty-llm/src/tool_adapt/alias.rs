use serde_json::{json, Map, Value};

use crate::ToolCall;

/// Known Modesty built-in tool names (and direct aliases) that never have
/// dotted sub-tools. Used to rescue hallucinated namespaced/dotted invocations
/// such as `terminal.terminal`, `loop_track.loop_track`, `body_state.body_state`,
/// `hindsight_recall.budget`, or `default_api:terminal`.
const KNOWN_BUILTIN_TOOLS: &[&str] = &[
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
    "subagent",
    "bg_task",
    "job",
    "tailscale_site",
    "self_rebuild",
    "search_session",
    "read_session",
    "hindsight_retain",
    "hindsight_reflect",
    "session_stats",
    "body_state",
    "loop_track",
    "apply_verified_diff",
    "peer_list",
    "peer_message",
    "plan_set",
    "plan_step",
    "goal_update",
    "mcp_plugin",
    "describe_tool",
    "fs_inspect",
    "kb_recall",
    "exec",
    "bash",
    "shell",
    "sh",
    "run_command",
    "execute_command",
    "sandbox_shell",
    "sandbox_test",
    "str_replace",
    "str_replace_editor",
    "replace_in_file",
    "patch_file",
    "create_file",
    "save_file",
    "view_file",
    "open_file",
    "cat_file",
    "grep",
    "ripgrep",
    "rg",
    "find_files",
    "glob_files",
    "ls",
    "list_files",
    "list_directory",
];

fn is_ident_segment(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Strip hallucinated namespace wrappers or doubled dotted names from a tool
/// call name (e.g. Glimmer 1.5 emitting `terminal.terminal`,
/// `loop_track.loop_track`, `body_state.body_state`, `hindsight_recall.budget`,
/// or `default_api:terminal`). Returns `Some(cleaned)` only when rewritten.
fn strip_hallucinated_namespace(raw_name: &str) -> Option<String> {
    let mut cur = raw_name.trim();
    let mut changed = false;

    // 1. Strip known synthetic namespace prefixes (case-insensitive).
    for prefix in [
        "default_api:",
        "default_api.",
        "functions.",
        "functions:",
        "builtin.",
        "builtin:",
        "tools.",
        "tools:",
    ] {
        if cur.len() > prefix.len() && cur[..prefix.len()].eq_ignore_ascii_case(prefix) {
            cur = cur[prefix.len()..].trim();
            changed = true;
            break;
        }
    }

    // 2. Collapse doubled `X.X` (case-insensitive) or dotted built-in wrappers such as
    //    `hindsight_recall.budget`, `tools.fs.read_file`, or `api.builtin.terminal`.
    if cur.contains('.') {
        let segs: Vec<&str> = cur.split('.').collect();
        if segs.len() >= 2 && segs.iter().all(|s| !s.is_empty() && is_ident_segment(s)) {
            let first = segs[0];
            let last = segs[segs.len() - 1];
            if segs.iter().all(|s| s.eq_ignore_ascii_case(first)) {
                return Some(first.to_string());
            }
            let first_lower = first.to_ascii_lowercase();
            let last_lower = last.to_ascii_lowercase();
            if KNOWN_BUILTIN_TOOLS.contains(&first_lower.as_str()) {
                return Some(first_lower);
            }
            if !first_lower.starts_with("mcp__")
                && KNOWN_BUILTIN_TOOLS.contains(&last_lower.as_str())
            {
                return Some(last_lower);
            }
        }
    }

    if changed && !cur.is_empty() {
        Some(cur.to_string())
    } else {
        None
    }
}

/// Strictly syntax-only repair for common local-model JSON argument glitches:
/// 1. Optional surrounding markdown ` ```json ... ``` ` code fence.
/// 2. Raw unescaped `\n`, `\r`, or `\t` control characters inside string literals.
/// 3. Trailing commas immediately preceding `}` or `]` outside string literals.
///
/// Never invents keys or values; returns `Some(Value::Object(_))` only if the
/// syntax-repaired text parses cleanly as a JSON object.
pub fn repair_json_object_args(raw: &str) -> Option<Value> {
    let mut s = raw.trim();
    if s.is_empty() || s.len() > 256 * 1024 {
        return None;
    }
    if let Some(rest) = s.strip_prefix("```") {
        let after_lang = rest
            .split_once('\n')
            .map(|(_, body)| body)
            .unwrap_or(rest)
            .trim();
        if let Some(inner) = after_lang.strip_suffix("```") {
            s = inner.trim();
        }
    }
    // Pass 1: escape raw control characters inside JSON string literals.
    let mut escaped = String::with_capacity(s.len() + 16);
    let mut in_str = false;
    let mut prev_backslash = false;
    for ch in s.chars() {
        if in_str {
            if prev_backslash {
                escaped.push(ch);
                prev_backslash = false;
            } else if ch == '\\' {
                escaped.push(ch);
                prev_backslash = true;
            } else if ch == '"' {
                escaped.push(ch);
                in_str = false;
            } else if ch == '\n' {
                escaped.push_str("\\n");
            } else if ch == '\r' {
                escaped.push_str("\\r");
            } else if ch == '\t' {
                escaped.push_str("\\t");
            } else {
                escaped.push(ch);
            }
        } else {
            if ch == '"' {
                in_str = true;
            }
            escaped.push(ch);
        }
    }
    // Pass 2: strip trailing commas before `}` or `]` outside string literals.
    let bytes = escaped.as_bytes();
    let mut cleaned = String::with_capacity(escaped.len());
    let mut in_str2 = false;
    let mut esc2 = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = escaped[i..].chars().next()?;
        let step = ch.len_utf8();
        if in_str2 {
            cleaned.push(ch);
            if esc2 {
                esc2 = false;
            } else if ch == '\\' {
                esc2 = true;
            } else if ch == '"' {
                in_str2 = false;
            }
            i += step;
            continue;
        }
        if ch == '"' {
            in_str2 = true;
            cleaned.push(ch);
            i += step;
            continue;
        }
        if ch == ',' {
            let rest_trimmed = escaped[i + step..].trim_start();
            if rest_trimmed.starts_with('}') || rest_trimmed.starts_with(']') {
                i += step;
                continue;
            }
        }
        cleaned.push(ch);
        i += step;
    }
    match serde_json::from_str::<Value>(&cleaned) {
        Ok(v) if v.is_object() => Some(v),
        _ => None,
    }
}

pub fn normalize_tool_call(tc: &ToolCall) -> ToolCall {
    let raw_name = tc.name.trim();
    let stripped = strip_hallucinated_namespace(raw_name);
    let effective_raw = stripped.as_deref().unwrap_or(raw_name);
    let lower_name = effective_raw.to_ascii_lowercase();
    let trimmed_args = tc.arguments.trim();
    let mut repaired_args: Option<String> = None;
    let args = if trimmed_args.is_empty() {
        json!({})
    } else {
        match serde_json::from_str::<Value>(trimmed_args) {
            Ok(v) if v.is_object() => v,
            _ => match repair_json_object_args(trimmed_args) {
                Some(v) => {
                    repaired_args = Some(v.to_string());
                    v
                }
                None => {
                    return match stripped {
                        Some(clean_name) => ToolCall {
                            id: tc.id.clone(),
                            name: clean_name,
                            arguments: tc.arguments.clone(),
                            extra_content: tc.extra_content.clone(),
                        },
                        None => tc.clone(),
                    };
                }
            },
        }
    };

    let (canonical_name, normalized_args) = match lower_name.as_str() {
        // Basalt TIR `fs_inspect` fallback -> `list_dir` / `search_files` / `read_file`
        "fs_inspect" => {
            let op = args
                .get("op")
                .or_else(|| args.get("action"))
                .and_then(|v| v.as_str())
                .unwrap_or("read")
                .trim()
                .to_ascii_lowercase();
            if matches!(op.as_str(), "ls" | "list" | "dir" | "tree") {
                let mut m = Map::new();
                if let Some(p) = first_str(&args, &["path", "dir", "directory", "target"]) {
                    m.insert("path".into(), Value::String(p));
                }
                if let Some(d) = first_u64(&args, &["max_depth", "depth"]) {
                    m.insert("max_depth".into(), json!(d));
                }
                if let Some(h) = args.get("show_hidden").and_then(|v| v.as_bool()) {
                    m.insert("show_hidden".into(), Value::Bool(h));
                }
                ("list_dir".to_string(), Value::Object(m))
            } else if matches!(op.as_str(), "rg" | "grep" | "search" | "glob" | "find") {
                let mut m = Map::new();
                if let Some(pat) = first_str(&args, &["pattern", "query", "regex", "text"]) {
                    m.insert("pattern".into(), Value::String(pat));
                }
                if let Some(p) = first_str(&args, &["path", "dir", "directory"]) {
                    m.insert("path".into(), Value::String(p));
                }
                if let Some(g) = first_str(&args, &["glob", "file_glob"]) {
                    m.insert("glob".into(), Value::String(g));
                }
                if matches!(op.as_str(), "glob" | "find") {
                    m.insert("target".into(), Value::String("files".into()));
                }
                ("search_files".to_string(), Value::Object(m))
            } else {
                let mut m = Map::new();
                if let Some(p) = first_str(&args, &["path", "file", "file_path"]) {
                    m.insert("path".into(), Value::String(p));
                }
                if let Some(off) = first_u64(&args, &["offset", "start_line", "line", "from"]) {
                    m.insert("offset".into(), json!(off));
                }
                if let Some(lim) = first_u64(&args, &["limit", "max_lines", "lines", "count"]) {
                    m.insert("limit".into(), json!(lim));
                } else if let (Some(start), Some(end)) = (
                    first_u64(&args, &["offset", "start_line", "from"]),
                    first_u64(&args, &["end_line", "to"]),
                ) {
                    if end >= start {
                        m.insert("limit".into(), json!((end - start + 1).clamp(1, 500)));
                    }
                }
                ("read_file".to_string(), Value::Object(m))
            }
        }
        // Basalt TIR `kb_recall` fallback -> `hindsight_recall`
        "kb_recall" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("query") {
                if let Some(q) = first_str(&args, &["q", "text", "prompt"]) {
                    m.insert("query".into(), Value::String(q));
                }
            }
            ("hindsight_recall".to_string(), Value::Object(m))
        }
        // Shell aliases (including TIR `sandbox_shell`/`sandbox_test`) -> `terminal`
        "terminal" | "exec" | "bash" | "shell" | "sh" | "run_command" | "execute_command"
        | "sandbox_shell" | "sandbox_test" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("command") {
                if let Some(cmd) = first_str(&args, &["cmd", "script", "shell_command"]) {
                    m.insert("command".into(), Value::String(cmd));
                }
            }
            ("terminal".to_string(), Value::Object(m))
        }
        // Edit aliases -> `edit_file`
        "edit_file" | "str_replace" | "str_replace_editor" | "replace_in_file" | "patch_file" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["file_path", "file", "filename"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if !m.contains_key("old_str") {
                if let Some(old) = first_str(&args, &["old_string", "old_text", "search", "target"])
                {
                    m.insert("old_str".into(), Value::String(old));
                }
            }
            if !m.contains_key("new_str") {
                if let Some(new) =
                    first_str(&args, &["new_string", "new_text", "replace", "replacement"])
                {
                    m.insert("new_str".into(), Value::String(new));
                }
            }
            ("edit_file".to_string(), Value::Object(m))
        }
        // Write aliases -> `write_file`
        "write_file" | "create_file" | "save_file" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["file_path", "file", "filename"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if !m.contains_key("content") {
                if let Some(c) = first_str(&args, &["text", "contents", "body"]) {
                    m.insert("content".into(), Value::String(c));
                }
            }
            ("write_file".to_string(), Value::Object(m))
        }
        // Read aliases -> `read_file`
        "read_file" | "view_file" | "open_file" | "cat_file" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["file_path", "file", "filename"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if !m.contains_key("offset") {
                if let Some(off) = first_u64(&args, &["start_line", "line", "from_line"]) {
                    m.insert("offset".into(), json!(off));
                }
            }
            if !m.contains_key("limit") {
                if let Some(lim) = first_u64(&args, &["max_lines", "num_lines", "count"]) {
                    m.insert("limit".into(), json!(lim));
                } else if let (Some(start), Some(end)) = (
                    first_u64(&args, &["offset", "start_line", "from_line"]),
                    first_u64(&args, &["end_line", "to_line"]),
                ) {
                    if end >= start {
                        m.insert("limit".into(), json!((end - start + 1).clamp(1, 500)));
                    }
                }
            }
            ("read_file".to_string(), Value::Object(m))
        }
        // Search aliases -> `search_files`
        "search_files" | "grep" | "ripgrep" | "rg" | "find_files" | "glob_files" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("pattern") {
                if let Some(pat) = first_str(&args, &["query", "regex", "search"]) {
                    m.insert("pattern".into(), Value::String(pat));
                }
            }
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["dir", "directory", "root"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if matches!(lower_name.as_str(), "find_files" | "glob_files")
                && !m.contains_key("target")
            {
                m.insert("target".into(), Value::String("files".into()));
            }
            ("search_files".to_string(), Value::Object(m))
        }
        // Directory listing aliases -> `list_dir`
        "list_dir" | "ls" | "list_files" | "list_directory" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                if let Some(p) = first_str(&args, &["dir", "directory", "root"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            ("list_dir".to_string(), Value::Object(m))
        }
        _ => {
            return match (stripped, repaired_args) {
                (Some(clean_name), Some(clean_args)) => ToolCall {
                    id: tc.id.clone(),
                    name: clean_name,
                    arguments: clean_args,
                    extra_content: tc.extra_content.clone(),
                },
                (Some(clean_name), None) => ToolCall {
                    id: tc.id.clone(),
                    name: clean_name,
                    arguments: tc.arguments.clone(),
                    extra_content: tc.extra_content.clone(),
                },
                (None, Some(clean_args)) => ToolCall {
                    id: tc.id.clone(),
                    name: tc.name.clone(),
                    arguments: clean_args,
                    extra_content: tc.extra_content.clone(),
                },
                (None, None) => tc.clone(),
            };
        }
    };

    ToolCall {
        id: tc.id.clone(),
        name: canonical_name,
        arguments: normalized_args.to_string(),
        extra_content: tc.extra_content.clone(),
    }
}

fn first_str(args: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(|v| v.as_str()) {
            return Some(s.to_string());
        }
    }
    None
}

fn first_u64(args: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(n) = args.get(*k).and_then(|v| v.as_u64()) {
            return Some(n);
        }
    }
    None
}

/// Safe, bounded read-only directory listing used by `list_dir` in both main runtime and subagents.
pub fn render_list_dir(
    root: &std::path::Path,
    max_depth: usize,
    show_hidden: bool,
) -> Result<String, String> {
    if !root.exists() {
        return Err(format!(
            "list_dir error: path '{}' does not exist",
            root.display()
        ));
    }
    if !root.is_dir() {
        return Err(format!(
            "list_dir error: '{}' is not a directory",
            root.display()
        ));
    }
    const MAX_ENTRIES: usize = 250;
    let depth_cap = max_depth.clamp(1, 4);
    let mut lines: Vec<String> = Vec::new();
    let mut truncated = false;

    fn walk(
        base: &std::path::Path,
        cur: &std::path::Path,
        depth: usize,
        depth_cap: usize,
        show_hidden: bool,
        lines: &mut Vec<String>,
        truncated: &mut bool,
    ) {
        if *truncated {
            return;
        }
        let Ok(rd) = std::fs::read_dir(cur) else {
            return;
        };
        let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let name_os = entry.file_name();
            let name = name_os.to_string_lossy();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            if matches!(name.as_ref(), "target" | "node_modules" | ".git") {
                let path = entry.path();
                let rel = slash_path(path.strip_prefix(base).unwrap_or(&path));
                lines.push(format!("{rel}/ (skipped)"));
                if lines.len() >= MAX_ENTRIES {
                    *truncated = true;
                    return;
                }
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            let rel = slash_path(path.strip_prefix(base).unwrap_or(&path));
            if ft.is_dir() {
                lines.push(format!("{rel}/"));
                if lines.len() >= MAX_ENTRIES {
                    *truncated = true;
                    return;
                }
                if depth < depth_cap {
                    walk(
                        base,
                        &path,
                        depth + 1,
                        depth_cap,
                        show_hidden,
                        lines,
                        truncated,
                    );
                }
            } else {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                lines.push(format!("{rel} ({size} B)"));
                if lines.len() >= MAX_ENTRIES {
                    *truncated = true;
                    return;
                }
            }
        }
    }

    walk(
        root,
        root,
        1,
        depth_cap,
        show_hidden,
        &mut lines,
        &mut truncated,
    );
    if lines.is_empty() {
        return Ok("(empty directory)".to_string());
    }
    let mut out = lines.join("\n");
    if truncated {
        out.push_str("\n[... truncated at 250 entries; narrow path or lower max_depth ...]");
    }
    Ok(out)
}

fn slash_path(rel: &std::path::Path) -> String {
    let mut parts = Vec::new();
    for comp in rel.components() {
        if let std::path::Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    parts.join("/")
}
