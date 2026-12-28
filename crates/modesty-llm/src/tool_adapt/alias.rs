use serde_json::{json, Map, Value};

use crate::ToolCall;

/// Known Modesty built-in tool names (and direct aliases) that never have
/// dotted sub-tools. Used to rescue hallucinated namespaced/dotted invocations
/// such as `terminal.terminal`, `loop_track.loop_track`, `body_state.body_state`,
/// `hindsight_recall.budget`, or `default_api:terminal`.
const KNOWN_BUILTIN_TOOLS: &[&str] = &[
    "read_file",
    "view_image",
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
    "other_work",
    "project",
    "project_note",
    "hindsight_retain",
    "hindsight_reflect",
    "hindsight_thoughts",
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
    "sys_probe",
    "sandbox_diff",
    "cua_inspect",
    "fork_think",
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

fn is_known_builtin_tool(lower: &str) -> bool {
    KNOWN_BUILTIN_TOOLS.contains(&lower)
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if !s
        .get(..prefix.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
    {
        return None;
    }
    let rest = s.get(prefix.len()..)?.trim();
    (!rest.is_empty()).then_some(rest)
}

fn collapse_dotted_builtin(s: &str) -> Option<String> {
    if !s.contains('.') {
        return None;
    }
    let segs: Vec<&str> = s.split('.').collect();
    if segs.len() < 2
        || !segs
            .iter()
            .all(|seg| !seg.is_empty() && is_ident_segment(seg))
    {
        return None;
    }
    let first = segs[0];
    let last = segs[segs.len() - 1];
    if segs.iter().all(|seg| seg.eq_ignore_ascii_case(first)) {
        return Some(first.to_string());
    }
    let first_lower = first.to_ascii_lowercase();
    let last_lower = last.to_ascii_lowercase();
    if is_known_builtin_tool(&first_lower) {
        return Some(first_lower);
    }
    if !first_lower.starts_with("mcp__") && is_known_builtin_tool(&last_lower) {
        return Some(last_lower);
    }
    None
}

/// Strip hallucinated namespace wrappers or doubled dotted names from a tool
/// call name (e.g. Glimmer 1.5 emitting `terminal.terminal`,
/// `loop_track.loop_track`, `body_state.body_state`, `hindsight_recall.budget`,
/// `mcp__external__sys_probe`, `external.sys_probe`, `external:sys_probe`,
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
        if let Some(rest) = strip_prefix_ci(cur, prefix) {
            cur = rest;
            changed = true;
            break;
        }
    }

    // 2. Unwrap hallucinated `mcp__external__<tool>`, `external.<tool>`, `external:<tool>`
    //    (case-insensitive) ONLY when `<tool>` resolves to a known built-in/TIR tool.
    for prefix in ["mcp__external__", "external.", "external:"] {
        if let Some(rest) = strip_prefix_ci(cur, prefix) {
            let fn_head = rest
                .split_once('(')
                .map(|(head, _)| head.trim())
                .unwrap_or(rest);
            let collapsed = collapse_dotted_builtin(fn_head);
            let candidate_lower = collapsed.as_deref().unwrap_or(fn_head).to_ascii_lowercase();
            if is_known_builtin_tool(&candidate_lower) {
                if rest.contains('(') {
                    return Some(rest.to_string());
                }
                return Some(candidate_lower);
            }
        }
    }

    // 3. Collapse doubled `X.X` (case-insensitive) or dotted built-in wrappers such as
    //    `hindsight_recall.budget`, `tools.fs.read_file`, or `api.builtin.terminal`.
    if let Some(collapsed) = collapse_dotted_builtin(cur) {
        return Some(collapsed);
    }

    if changed && !cur.is_empty() {
        Some(cur.to_string())
    } else {
        None
    }
}

fn strip_matching_quotes(s: &str) -> &str {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

fn normalize_sys_probe_name(raw: &str) -> String {
    strip_matching_quotes(raw)
        .trim()
        .trim_start_matches(':')
        .trim()
        .to_ascii_lowercase()
}

fn parse_call_style_sys_probe(raw_name: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw_name.trim();
    let open = trimmed.find('(')?;
    if !trimmed.ends_with(')') {
        return None;
    }
    let head = trimmed[..open].trim();
    if !head.eq_ignore_ascii_case("sys_probe") {
        return None;
    }
    let inner = trimmed[open + 1..trimmed.len() - 1].trim();
    if inner.is_empty() {
        return Some((String::new(), None));
    }
    let mut parts = inner.splitn(2, ',');
    let raw_probe = parts.next().unwrap_or("");
    let probe = normalize_sys_probe_name(raw_probe);
    let target = parts
        .next()
        .map(strip_matching_quotes)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((probe, target))
}

fn rescue_sys_probe_non_object_args(raw_args: &str) -> Option<Value> {
    let trimmed = raw_args.trim();
    if trimmed.is_empty() || trimmed.starts_with('{') || trimmed.starts_with('[') {
        return None;
    }
    let unquoted = match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::String(s)) => s,
        Ok(_) => return None,
        Err(_) => strip_matching_quotes(trimmed).to_string(),
    };
    let clean = unquoted.trim();
    if clean.is_empty() || clean.contains('{') || clean.contains('}') {
        return None;
    }
    let mut parts = clean.split_whitespace();
    let raw_probe = parts.next()?;
    if !raw_probe
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
    {
        return None;
    }
    let probe = normalize_sys_probe_name(raw_probe);
    if probe.is_empty() {
        return None;
    }
    let mut m = Map::new();
    m.insert("probe".into(), Value::String(probe));
    if let Some(target) = parts.next() {
        let rest: Vec<&str> = std::iter::once(target).chain(parts).collect();
        let joined = strip_matching_quotes(&rest.join(" ")).trim().to_string();
        if !joined.is_empty() {
            m.insert("target".into(), Value::String(joined));
        }
    }
    Some(Value::Object(m))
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
    let call_style_sys_probe = parse_call_style_sys_probe(effective_raw);
    let lower_name = if call_style_sys_probe.is_some() {
        "sys_probe".to_string()
    } else {
        effective_raw.to_ascii_lowercase()
    };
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
                    if lower_name == "sys_probe" {
                        if let Some(rescued) = rescue_sys_probe_non_object_args(trimmed_args) {
                            rescued
                        } else if let Some((probe, target)) = call_style_sys_probe {
                            let mut m = Map::new();
                            if !probe.is_empty() {
                                m.insert("probe".into(), Value::String(probe));
                            }
                            if let Some(t) = target {
                                m.insert("target".into(), Value::String(t));
                            }
                            return ToolCall {
                                id: tc.id.clone(),
                                name: "sys_probe".to_string(),
                                arguments: Value::Object(m).to_string(),
                                extra_content: tc.extra_content.clone(),
                            };
                        } else {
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
                    } else {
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
                }
            },
        }
    };

    let (canonical_name, normalized_args) = match lower_name.as_str() {
        // `sys_probe` syntax rescue: call-style `sys_probe(:git_branch )`, leading `:`,
        // whitespace padding, and `command`/`cmd`/`op`/`action` alias keys -> `probe`.
        "sys_probe" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            let raw_probe = first_nonempty_str(&args, &["probe", "command", "cmd", "op", "action"])
                .or_else(|| {
                    call_style_sys_probe
                        .as_ref()
                        .map(|(p, _)| p.clone())
                        .filter(|p| !p.is_empty())
                });
            if let Some(raw_p) = raw_probe {
                let norm_p = normalize_sys_probe_name(&raw_p);
                if !norm_p.is_empty() {
                    m.insert("probe".into(), Value::String(norm_p));
                }
            }
            if !has_nonempty_str(&m, "target") {
                if let Some(t) = call_style_sys_probe.as_ref().and_then(|(_, t)| t.clone()) {
                    m.insert("target".into(), Value::String(t));
                }
            }
            for k in ["target", "unit", "rev"] {
                if let Some(Value::String(s)) = m.get(k).cloned() {
                    let trimmed = s.trim().to_string();
                    if trimmed != s {
                        m.insert(k.into(), Value::String(trimmed));
                    }
                }
            }
            ("sys_probe".to_string(), Value::Object(m))
        }
        // Basalt TIR `fs_inspect` fallback -> `list_dir` / `search_files` / `read_file`
        "fs_inspect" => {
            let op = args
                .get("op")
                .or_else(|| args.get("action"))
                .or_else(|| args.get("mode"))
                .and_then(|v| v.as_str())
                .unwrap_or("read")
                .trim()
                .to_ascii_lowercase();
            if matches!(op.as_str(), "ls" | "list" | "dir" | "tree") {
                let mut m = Map::new();
                if let Some(p) = first_str(&args, &["path", "dir", "directory", "target", "file"]) {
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
                } else if let Some(t) = args
                    .get("target")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty()
                            && !s.eq_ignore_ascii_case("files")
                            && !s.eq_ignore_ascii_case("content")
                    })
                {
                    m.insert("path".into(), Value::String(t.to_string()));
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
                if let Some(p) = first_str(&args, &["path", "file", "file_path", "target"]) {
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
            if !m.contains_key("replace_all") {
                if let Some(v) = args.get("replaceAll").and_then(|v| v.as_bool()) {
                    m.insert("replace_all".into(), Value::Bool(v));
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
        "view_image" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !m.contains_key("path") {
                let names = [
                    "image_path",
                    "file_path",
                    "file",
                    "filename",
                    "image",
                    "url",
                ];
                if let Some(p) = first_str(&args, &names) {
                    let p = p.strip_prefix("file://").unwrap_or(&p).to_string();
                    m.insert("path".into(), Value::String(p));
                }
            }
            ("view_image".to_string(), Value::Object(m))
        }
        // Search aliases -> `search_files`
        "search_files" | "grep" | "ripgrep" | "rg" | "find_files" | "glob_files" => {
            let mut m = args.as_object().cloned().unwrap_or_default();
            if !has_nonempty_str(&m, "pattern") {
                if let Some(pat) = first_nonempty_str(&args, &["query", "regex", "search"]) {
                    m.insert("pattern".into(), Value::String(pat));
                }
            }
            if !has_nonempty_str(&m, "path") {
                if let Some(p) = first_nonempty_str(&args, &["dir", "directory", "root"]) {
                    m.insert("path".into(), Value::String(p));
                }
            }
            if !has_nonempty_str(&m, "glob") {
                if let Some(g) = first_nonempty_str(&args, &["file_glob"]) {
                    m.insert("glob".into(), Value::String(g));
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

fn first_nonempty_str(args: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn has_nonempty_str(m: &Map<String, Value>, key: &str) -> bool {
    m.get(key)
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(name: &str, args: Value) -> ToolCall {
        ToolCall {
            id: "t1".into(),
            name: name.into(),
            arguments: args.to_string(),
            extra_content: None,
        }
    }

    #[test]
    fn unwraps_mcp_external_and_external_prefixes_for_known_builtins() {
        for raw_name in [
            "mcp__external__sys_probe",
            "MCP__EXTERNAL__sys_probe",
            "external.sys_probe",
            "external:sys_probe",
            "default_api:mcp__external__sys_probe",
        ] {
            let norm = normalize_tool_call(&mk(raw_name, json!({"probe": "git_branch"})));
            assert_eq!(norm.name, "sys_probe", "raw_name={raw_name}");
        }

        for (raw, expected) in [
            ("mcp__external__read_file", "read_file"),
            ("mcp__external__view_image", "view_image"),
            ("external.search_files", "search_files"),
            ("external:list_dir", "list_dir"),
            ("mcp__external__edit_file", "edit_file"),
            ("mcp__external__write_file", "write_file"),
            ("mcp__external__terminal", "terminal"),
            ("mcp__external__sandbox_diff", "sandbox_diff"),
            ("mcp__external__cua_inspect", "cua_inspect"),
            ("mcp__external__fork_think", "fork_think"),
        ] {
            let norm = normalize_tool_call(&mk(raw, json!({})));
            assert_eq!(norm.name, expected, "raw={raw}");
        }

        // Unknown external tools are NOT falsely unwrapped.
        for unknown in [
            "mcp__external__nonexistent_widget",
            "external.nonexistent_widget",
            "external:nonexistent_widget",
        ] {
            let norm = normalize_tool_call(&mk(unknown, json!({})));
            assert_eq!(norm.name, unknown);
        }
    }

    #[test]
    fn rescues_sys_probe_call_style_colons_and_alias_keys() {
        let call_style = normalize_tool_call(&ToolCall {
            id: "c1".into(),
            name: "sys_probe(:git_branch )".into(),
            arguments: "{}".into(),
            extra_content: None,
        });
        assert_eq!(call_style.name, "sys_probe");
        let a1: Value = serde_json::from_str(&call_style.arguments).unwrap();
        assert_eq!(a1["probe"], "git_branch");

        let bare_arg = normalize_tool_call(&ToolCall {
            id: "c2".into(),
            name: "mcp__external__sys_probe".into(),
            arguments: ":git_branch ".into(),
            extra_content: None,
        });
        assert_eq!(bare_arg.name, "sys_probe");
        let a2: Value = serde_json::from_str(&bare_arg.arguments).unwrap();
        assert_eq!(a2["probe"], "git_branch");

        for key in ["command", "cmd", "op", "action"] {
            let aliased = normalize_tool_call(&mk(
                "sys_probe",
                json!({ key: " :git_status ", "target": " . " }),
            ));
            assert_eq!(aliased.name, "sys_probe");
            let v: Value = serde_json::from_str(&aliased.arguments).unwrap();
            assert_eq!(v["probe"], "git_status", "key={key}");
            assert_eq!(v["target"], ".");
        }
    }

    #[test]
    fn normalizes_search_files_and_fs_inspect_aliases() {
        let sf = normalize_tool_call(&mk(
            "search_files",
            json!({"query": "fn main", "dir": "crates", "file_glob": "*.rs"}),
        ));
        assert_eq!(sf.name, "search_files");
        let sf_a: Value = serde_json::from_str(&sf.arguments).unwrap();
        assert_eq!(sf_a["pattern"], "fn main");
        assert_eq!(sf_a["path"], "crates");
        assert_eq!(sf_a["glob"], "*.rs");

        let sf_regex = normalize_tool_call(&mk(
            "search_files",
            json!({"pattern": "", "regex": "pub struct", "directory": "src"}),
        ));
        let sf_r: Value = serde_json::from_str(&sf_regex.arguments).unwrap();
        assert_eq!(sf_r["pattern"], "pub struct");
        assert_eq!(sf_r["path"], "src");

        let fi_stat = normalize_tool_call(&mk(
            "fs_inspect",
            json!({"op": "stat", "target": "Cargo.toml"}),
        ));
        assert_eq!(fi_stat.name, "read_file");
        let fi_s: Value = serde_json::from_str(&fi_stat.arguments).unwrap();
        assert_eq!(fi_s["path"], "Cargo.toml");

        let fi_outline = normalize_tool_call(&mk(
            "fs_inspect",
            json!({"op": "outline", "file": "src/lib.rs"}),
        ));
        assert_eq!(fi_outline.name, "read_file");
        let fi_o: Value = serde_json::from_str(&fi_outline.arguments).unwrap();
        assert_eq!(fi_o["path"], "src/lib.rs");

        let fi_glob = normalize_tool_call(&mk(
            "fs_inspect",
            json!({"op": "glob", "file_glob": "*.rs", "target": "crates"}),
        ));
        assert_eq!(fi_glob.name, "search_files");
        let fi_g: Value = serde_json::from_str(&fi_glob.arguments).unwrap();
        assert_eq!(fi_g["glob"], "*.rs");
        assert_eq!(fi_g["path"], "crates");
        assert_eq!(fi_g["target"], "files");
    }

    #[test]
    fn strip_prefix_ci_is_utf8_safe_on_multibyte_tool_names() {
        for raw_name in [
            "🚀_sys_probe",
            "éééééééé_tool",
            "🔥🔥🔥external.sys_probe",
            "中文前缀_mcp__external__read_file",
            "mcp__external__🚀",
        ] {
            let norm = normalize_tool_call(&mk(raw_name, json!({})));
            assert_eq!(norm.name, raw_name);
        }
        assert_eq!(strip_prefix_ci("🚀_sys_probe", "tools:"), None);
        assert_eq!(strip_prefix_ci("éééééééé_tool", "mcp__external__"), None);
        assert_eq!(strip_prefix_ci("TOOLS:  ", "tools:"), None);
        assert_eq!(
            strip_prefix_ci("MCP__EXTERNAL__sys_probe", "mcp__external__"),
            Some("sys_probe")
        );
    }

    #[test]
    fn edit_file_and_aliases_preserve_replace_all() {
        for raw_name in ["edit_file", "str_replace", "patch_file"] {
            let norm_true = normalize_tool_call(&mk(
                raw_name,
                json!({
                    "file_path": "a.rs",
                    "old_string": "foo",
                    "new_string": "bar",
                    "replace_all": true
                }),
            ));
            assert_eq!(norm_true.name, "edit_file");
            let v: Value = serde_json::from_str(&norm_true.arguments).unwrap();
            assert_eq!(v["path"], "a.rs");
            assert_eq!(v["old_str"], "foo");
            assert_eq!(v["new_str"], "bar");
            assert_eq!(v["replace_all"], true);

            let norm_false = normalize_tool_call(&mk(
                raw_name,
                json!({
                    "path": "a.rs",
                    "old_str": "foo",
                    "new_str": "bar",
                    "replace_all": false
                }),
            ));
            let vf: Value = serde_json::from_str(&norm_false.arguments).unwrap();
            assert_eq!(vf["replace_all"], false);
        }
    }
}
