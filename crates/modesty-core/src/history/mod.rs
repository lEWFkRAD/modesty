use std::collections::{HashMap, VecDeque};

use serde_json::Value;

use crate::config::ThinkingLevel;
use crate::events::TodoItem;
use crate::store::ChatMessage;

pub(crate) fn extract_tool_call_descriptors(tool_calls: &Value) -> Vec<(String, Option<String>)> {
    let Some(arr) = tool_calls.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let id = item
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("synthetic_call_{idx}"));
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .or_else(|| item.pointer("/function/name").and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        out.push((id, name));
    }
    out
}

/// Sanitize loaded conversation history so every `assistant` message with `tool_calls`
/// is immediately followed by matching `role == "tool"` messages for every call ID, and
/// any stray orphan `role == "tool"` messages (e.g. from a late timeout or interrupted turn)
/// are dropped. Returns the number of repairs made (inserted closures + dropped orphans).
pub fn sanitize_tool_call_history(history: &mut Vec<ChatMessage>) -> usize {
    sanitize_tool_call_history_with_tracked(history, &mut [])
}

fn sanitize_tool_call_history_with_tracked(
    history: &mut Vec<ChatMessage>,
    tracked_abs_indices: &mut [Option<usize>],
) -> usize {
    if history.is_empty() {
        return 0;
    }
    let old = std::mem::take(history);
    let mut old_to_new: Vec<Option<usize>> = vec![None; old.len()];
    let mut clean: Vec<ChatMessage> = Vec::with_capacity(old.len() + 4);
    let mut repairs = 0usize;
    let mut i = 0usize;

    while i < old.len() {
        let msg = &old[i];
        if msg.role == "tool" {
            // Orphan tool message not immediately following an assistant tool_calls block.
            repairs += 1;
            i += 1;
            continue;
        }
        if msg.role == "assistant" {
            let calls = msg
                .tool_calls
                .as_ref()
                .map(extract_tool_call_descriptors)
                .unwrap_or_default();
            if !calls.is_empty() {
                old_to_new[i] = Some(clean.len());
                clean.push(msg.clone());
                i += 1;

                // Collect the immediately following contiguous run of `tool` messages,
                // deduplicating, dropping orphans, and canonicalizing into exact `calls` order
                // so strict providers (Gemini, Anthropic, OpenAI) never reject out-of-order replay.
                let expected_ids: std::collections::HashSet<&str> =
                    calls.iter().map(|(id, _)| id.as_str()).collect();
                let mut matched_by_id: HashMap<String, (usize, ChatMessage)> =
                    HashMap::with_capacity(calls.len());
                let mut unidentified: VecDeque<(usize, ChatMessage)> = VecDeque::new();
                let mut observed_id_order: Vec<String> = Vec::with_capacity(calls.len());

                while i < old.len() && old[i].role == "tool" {
                    let tmsg = &old[i];
                    match tmsg.tool_call_id.as_deref() {
                        Some(cid) if !cid.is_empty() => {
                            if expected_ids.contains(cid) && !matched_by_id.contains_key(cid) {
                                observed_id_order.push(cid.to_string());
                                matched_by_id.insert(cid.to_string(), (i, tmsg.clone()));
                            } else {
                                // Duplicate or mismatched orphan tool message
                                repairs += 1;
                            }
                        }
                        _ => {
                            if matched_by_id.len() + unidentified.len() < calls.len() {
                                unidentified.push_back((i, tmsg.clone()));
                            } else {
                                repairs += 1;
                            }
                        }
                    }
                    i += 1;
                }

                // Detect whether identified responses arrived out of call order.
                let expected_order_for_observed: Vec<&str> = calls
                    .iter()
                    .map(|(id, _)| id.as_str())
                    .filter(|id| matched_by_id.contains_key(*id))
                    .collect();
                if observed_id_order
                    .iter()
                    .map(String::as_str)
                    .ne(expected_order_for_observed)
                {
                    repairs += 1;
                }

                // Emit matched responses and closures strictly in emitted `calls` order.
                for (tc_id, tc_name) in calls {
                    if let Some((orig_i, m)) = matched_by_id.remove(&tc_id) {
                        old_to_new[orig_i] = Some(clean.len());
                        clean.push(m);
                    } else if let Some((orig_i, m)) = unidentified.pop_front() {
                        old_to_new[orig_i] = Some(clean.len());
                        clean.push(m);
                    } else {
                        clean.push(ChatMessage {
                            role: "tool".to_string(),
                            content: "[tool call interrupted before completing]".to_string(),
                            reasoning_content: None,
                            tool_call_id: Some(tc_id),
                            name: tc_name,
                            tool_calls: None,
                            images: None,
                            tir_hops: None,
                        });
                        repairs += 1;
                    }
                }
                continue;
            }
        }
        old_to_new[i] = Some(clean.len());
        clean.push(msg.clone());
        i += 1;
    }

    for slot in tracked_abs_indices.iter_mut() {
        if let Some(old_i) = *slot {
            *slot = old_to_new.get(old_i).copied().flatten();
        }
    }

    *history = clean;
    repairs
}

/// Harness-side "Outer KV-Fold": keeps the active user turn completely verbatim
/// (preserving reasoning_content, images, and active tool outputs for Basalt KV prefix cache),
/// strips older reasoning/images from completed turns, and keeps the last 3 user turns' tool
/// outputs unfolded so immediate follow-ups never lose data or churn KV cache. Only tool outputs
/// older than the last 3 user turns and larger than 6 KB are folded.
pub fn fold_completed_turns_history(history: &mut [ChatMessage]) {
    let _ = fold_completed_turns_history_with_todos(history, &[]);
}

/// Same as `fold_completed_turns_history`, returning `true` if any prior tool message was folded
/// and compactly re-anchoring active session checklist items onto the last folded marker only
/// when compaction actually occurs (leaving the top system prompt 100% immutable for KV cache).
pub fn fold_completed_turns_history_with_todos(
    history: &mut [ChatMessage],
    todos: &[TodoItem],
) -> bool {
    fold_completed_turns_history_with_stats(history, todos).0 > 0
}

pub(crate) const MAX_CONSECUTIVE_EMPTY_RETRIES: u32 = 2;
pub(crate) const MAX_TOTAL_EMPTY_RETRIES_PER_TURN: u32 = 6;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EmptyRetryDirective {
    pub(crate) strip_prior_reasoning: bool,
    pub(crate) thinking_override: Option<ThinkingLevel>,
    pub(crate) temperature_override: Option<f32>,
    pub(crate) disable_tir: bool,
    pub(crate) nudge: String,
}

pub(crate) fn round_temp_2dp(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}

/// Build an escalating per-attempt retry plan after an empty (or reasoning-only) completion so
/// consecutive retries never replay the identical prompt, prior reasoning, effort, and sampling.
pub(crate) fn build_empty_retry_directive(
    pass: u32,
    had_reasoning: bool,
    after_tool_result: bool,
    base_thinking: ThinkingLevel,
    base_temp: Option<f32>,
    is_qwen: bool,
    is_tir: bool,
) -> EmptyRetryDirective {
    let cur_temp = base_temp.unwrap_or(if is_qwen { 0.7 } else { 0.6 });
    if pass <= 1 {
        let thinking_override = if had_reasoning {
            match base_thinking {
                ThinkingLevel::Max => Some(ThinkingLevel::Medium),
                ThinkingLevel::High | ThinkingLevel::Medium => Some(ThinkingLevel::Low),
                ThinkingLevel::Low | ThinkingLevel::Off => None,
            }
        } else {
            None
        };
        let next_temp = if base_temp == Some(0.0) {
            0.2
        } else if cur_temp >= 0.9 {
            (cur_temp - 0.15).max(0.2)
        } else {
            (cur_temp + 0.1).min(1.0)
        };
        let nudge = if had_reasoning && after_tool_result {
            if is_tir {
                "[Harness note: your previous step ended after thinking without producing a visible reply or an outer tool call following the tool result above. Accept the tool output as-is, adjust your plan briefly, and either call a different outer tool now or write a concise reply directly.]".to_string()
            } else {
                "[Harness note: your previous step ended after thinking without producing a visible reply or a tool call following the tool result above. Accept the tool output as-is, adjust your plan briefly, and either call a different tool now or write a concise reply directly.]".to_string()
            }
        } else if had_reasoning {
            if is_tir {
                "[Harness note: your previous step ended after thinking without producing a visible reply or an outer tool call (e.g. a reasoning cycle or cutoff). Do not repeat stalled inline reads; either call a standard outer tool (such as terminal, read_file, or write_file) now, or output your final answer directly.]".to_string()
            } else {
                "[Harness note: your previous step ended after thinking without producing a visible reply or a tool call (e.g. a reasoning cycle or cutoff). Call a declared tool (such as terminal, read_file, or write_file) now, or output your final answer directly.]".to_string()
            }
        } else {
            "[Harness note: your previous step returned an empty response with no tool call. Proceed directly: call a tool if you still need data, or output your final answer now.]".to_string()
        };
        EmptyRetryDirective {
            // Pass 1 keeps in-turn reasoning when the previous step followed a tool
            // result: the Qwen4 template renders current-turn reasoning, so stripping it
            // invalidates the warm KV prefix. Pass 2 (below) still strips.
            strip_prior_reasoning: had_reasoning && !after_tool_result,
            thinking_override,
            temperature_override: Some(round_temp_2dp(next_temp)),
            disable_tir: false,
            nudge,
        }
    } else {
        let thinking_override = if had_reasoning {
            Some(ThinkingLevel::Off)
        } else {
            match base_thinking {
                ThinkingLevel::Max | ThinkingLevel::High | ThinkingLevel::Medium => {
                    Some(ThinkingLevel::Low)
                }
                ThinkingLevel::Low | ThinkingLevel::Off => None,
            }
        };
        let next_temp = if cur_temp >= 0.5 {
            (cur_temp - 0.25).clamp(0.2, 0.9)
        } else {
            (cur_temp + 0.35).clamp(0.2, 0.9)
        };
        let nudge = if after_tool_result {
            "Continue from the last tool result above and respond directly now with either your next tool call or a brief visible update on what failed and what to do next.".to_string()
        } else {
            "Continue and respond directly now with your visible reply or next tool call."
                .to_string()
        };
        EmptyRetryDirective {
            strip_prior_reasoning: true,
            thinking_override,
            temperature_override: Some(round_temp_2dp(next_temp)),
            disable_tir: is_tir,
            nudge,
        }
    }
}

/// Shared empty-completion retry tracker used by both main turns (`run_rounds`) and subagent workers.
#[derive(Debug, Default, Clone)]
pub(crate) struct EmptyRetryTracker {
    pub(crate) consecutive: u32,
    pub(crate) total: u32,
}

/// Parameters describing an empty-completion round for retry escalation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EmptyRetryContext<'a> {
    pub(crate) has_more_rounds: bool,
    pub(crate) had_reasoning: bool,
    pub(crate) after_tool_result: bool,
    pub(crate) active_model: &'a str,
    pub(crate) base_thinking: ThinkingLevel,
    pub(crate) base_temp: Option<f32>,
    pub(crate) is_tir: bool,
}

impl EmptyRetryTracker {
    pub(crate) fn reset_consecutive(&mut self) {
        self.consecutive = 0;
    }

    pub(crate) fn next_directive(
        &mut self,
        ctx: EmptyRetryContext<'_>,
    ) -> Option<EmptyRetryDirective> {
        if !ctx.has_more_rounds
            || self.consecutive >= MAX_CONSECUTIVE_EMPTY_RETRIES
            || self.total >= MAX_TOTAL_EMPTY_RETRIES_PER_TURN
        {
            return None;
        }
        self.consecutive += 1;
        self.total += 1;
        let is_qwen = ctx.active_model.to_ascii_lowercase().contains("qwen");
        Some(build_empty_retry_directive(
            self.consecutive,
            ctx.had_reasoning,
            ctx.after_tool_result,
            ctx.base_thinking,
            ctx.base_temp,
            is_qwen,
            ctx.is_tir,
        ))
    }
}

/// Approximate bytes a JSON value occupies when serialized, without allocating a String.
fn json_value_byte_len(val: &Value) -> usize {
    fn number_len(n: &serde_json::Number) -> usize {
        if let Some(i) = n.as_i64() {
            let mut v = i.unsigned_abs();
            let mut len = 1usize;
            while v >= 10 {
                v /= 10;
                len += 1;
            }
            return len + usize::from(i < 0);
        }
        if let Some(u) = n.as_u64() {
            let mut v = u;
            let mut len = 1usize;
            while v >= 10 {
                v /= 10;
                len += 1;
            }
            return len;
        }
        n.to_string().len()
    }
    fn string_len(s: &str) -> usize {
        let mut len = s.len() + 2;
        for b in s.bytes() {
            if matches!(b, b'"' | b'\\' | b'\n' | b'\r' | b'\t') {
                len += 1;
            } else if b < 0x20 {
                len += 5;
            }
        }
        len
    }
    match val {
        Value::Null => 4,
        Value::Bool(true) => 4,
        Value::Bool(false) => 5,
        Value::Number(n) => number_len(n),
        Value::String(s) => string_len(s),
        Value::Array(items) => {
            let mut len = 2usize;
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    len += 1;
                }
                len += json_value_byte_len(item);
            }
            len
        }
        Value::Object(map) => {
            let mut len = 2usize;
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    len += 1;
                }
                len += string_len(k) + 1 + json_value_byte_len(v);
            }
            len
        }
    }
}

/// Convert character/byte estimate to tokens at ~3.2 chars/token (code/JSON-heavy prompts
/// tokenize denser than the old optimistic `/4`), avoiding floating point.
pub(crate) fn bytes_to_estimated_tokens(bytes: usize) -> usize {
    bytes.saturating_mul(10) / 32
}

/// Hidden tool-schema bytes Barbatos injects into the system message (Tier-0 + Tier-1 TIR
/// kernel schemas + batch suffix) which Modesty never sees in `msgs`.
pub(crate) const TIR_TOOL_SCHEMA_RESERVE_BYTES: usize = 6 * 1024;

/// Estimated token reserve for the serialized outer tool schemas, plus Barbatos' hidden TIR
/// tool schemas when `include_tir_reserve` is true. Compute once per turn from the fixed tool
/// surface.
pub fn estimate_tool_schema_tokens_for_profile(
    tools: &[Value],
    include_tir_reserve: bool,
) -> usize {
    let mut bytes = if include_tir_reserve {
        TIR_TOOL_SCHEMA_RESERVE_BYTES + 2
    } else {
        2
    };
    for (i, tool) in tools.iter().enumerate() {
        if i > 0 {
            bytes += 1;
        }
        bytes += json_value_byte_len(tool);
    }
    bytes_to_estimated_tokens(bytes)
}

/// Estimated token reserve for the serialized outer tool schemas plus Barbatos' hidden TIR
/// tool schemas. Compute once per turn from the fixed tool surface.
pub fn estimate_tool_schema_tokens(tools: &[Value]) -> usize {
    estimate_tool_schema_tokens_for_profile(tools, true)
}

/// Estimate per-message tokens (~3.2 chars/token) across content, reasoning, and tool calls
/// without allocating a serialized string for `tool_calls`.
pub fn estimate_message_tokens(msg: &ChatMessage) -> usize {
    let bytes = msg.content.len()
        + msg.reasoning_content.as_deref().map_or(0, str::len)
        + msg.tool_calls.as_ref().map_or(0, json_value_byte_len);
    bytes_to_estimated_tokens(bytes)
}

/// Rough token estimate (~3.2 chars/token) across message content, reasoning, and tool calls.
pub fn estimate_messages_tokens(msgs: &[ChatMessage]) -> usize {
    let bytes: usize = msgs
        .iter()
        .map(|m| {
            m.content.len()
                + m.reasoning_content.as_deref().map_or(0, str::len)
                + m.tool_calls.as_ref().map_or(0, json_value_byte_len)
        })
        .sum();
    bytes_to_estimated_tokens(bytes)
}

const TOOL_CALL_ARG_COMPACT_THRESHOLD: usize = 1024;
const TOOL_CALL_ARG_HEAD_BYTES: usize = 360;
const TOOL_CALL_ARG_TAIL_BYTES: usize = 240;

const FILE_EDIT_ARG_COMPACT_THRESHOLD: usize = 512;
const FILE_EDIT_ARG_HEAD_BYTES: usize = 180;
const FILE_EDIT_ARG_TAIL_BYTES: usize = 120;

#[derive(Clone, Copy)]
struct ArgCompactPolicy {
    threshold: usize,
    head_bytes: usize,
    tail_bytes: usize,
    payload_keys_only: Option<&'static [&'static str]>,
}

impl ArgCompactPolicy {
    const DEFAULT: Self = Self {
        threshold: TOOL_CALL_ARG_COMPACT_THRESHOLD,
        head_bytes: TOOL_CALL_ARG_HEAD_BYTES,
        tail_bytes: TOOL_CALL_ARG_TAIL_BYTES,
        payload_keys_only: None,
    };
    const FILE_EDIT: Self = Self {
        threshold: FILE_EDIT_ARG_COMPACT_THRESHOLD,
        head_bytes: FILE_EDIT_ARG_HEAD_BYTES,
        tail_bytes: FILE_EDIT_ARG_TAIL_BYTES,
        payload_keys_only: Some(&["content", "old_str", "new_str", "diff"]),
    };
}

fn compact_long_arg_string_with(s: &str, policy: ArgCompactPolicy) -> Option<String> {
    if s.len() <= policy.threshold {
        return None;
    }
    let old_len = s.len();
    let head_end = s.floor_char_boundary(policy.head_bytes.min(old_len));
    let tail_start = s.ceil_char_boundary(old_len.saturating_sub(policy.tail_bytes));
    let head = &s[..head_end];
    let tail = &s[tail_start..];
    let compacted = format!(
        "{head}\n... [compacted {old_len} chars from earlier tool call argument] ...\n{tail}"
    );
    (compacted.len() < old_len).then_some(compacted)
}

fn compact_json_arg_values(val: &mut Value, policy: ArgCompactPolicy) -> bool {
    match val {
        Value::String(s) => {
            if let Some(compacted) = compact_long_arg_string_with(s, policy) {
                *s = compacted;
                true
            } else {
                false
            }
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                if compact_json_arg_values(item, policy) {
                    changed = true;
                }
            }
            changed
        }
        Value::Object(map) => {
            let mut changed = false;
            for (k, v) in map.iter_mut() {
                if k == "path" || k == "repo_dir" {
                    continue;
                }
                if let Some(allowed) = policy.payload_keys_only {
                    if !allowed.contains(&k.as_str()) {
                        continue;
                    }
                }
                if compact_json_arg_values(v, policy) {
                    changed = true;
                }
            }
            changed
        }
        _ => false,
    }
}

/// Compact oversized string payloads inside `tool_calls` arguments (e.g. `write_file` file bodies
/// or large `edit_file`/heredoc arguments) while keeping tool IDs, names, small metadata fields
/// (like `path`/`repo_dir`), and valid JSON structure intact. Returns characters saved.
fn compact_tool_calls_value(tool_calls: &mut Value) -> usize {
    let Some(arr) = tool_calls.as_array_mut() else {
        return 0;
    };
    let mut saved_chars = 0usize;
    for call in arr.iter_mut() {
        let tool_name = call
            .pointer("/function/name")
            .and_then(|v| v.as_str())
            .or_else(|| call.get("name").and_then(|v| v.as_str()))
            .map(str::trim)
            .unwrap_or("");
        let policy = if matches!(
            tool_name,
            "write_file" | "edit_file" | "apply_verified_diff"
        ) {
            ArgCompactPolicy::FILE_EDIT
        } else {
            ArgCompactPolicy::DEFAULT
        };
        let has_fn_args = call
            .get("function")
            .and_then(|f| f.get("arguments"))
            .is_some();
        let args_slot = if has_fn_args {
            call.get_mut("function")
                .and_then(|f| f.get_mut("arguments"))
        } else {
            call.get_mut("arguments")
        };
        let Some(args_val) = args_slot else {
            continue;
        };
        match args_val {
            Value::String(raw) if raw.len() > policy.threshold => {
                let old_len = raw.len();
                if let Ok(mut parsed) = serde_json::from_str::<Value>(raw) {
                    if compact_json_arg_values(&mut parsed, policy) {
                        if let Ok(re_encoded) = serde_json::to_string(&parsed) {
                            if re_encoded.len() < old_len {
                                saved_chars += old_len - re_encoded.len();
                                *raw = re_encoded;
                            }
                        }
                    }
                } else if let Some(compacted) = compact_long_arg_string_with(raw, policy) {
                    saved_chars += old_len.saturating_sub(compacted.len());
                    *raw = compacted;
                }
            }
            Value::Object(_) | Value::Array(_) => {
                let before_len = args_val.to_string().len();
                if before_len > policy.threshold && compact_json_arg_values(args_val, policy) {
                    let after_len = args_val.to_string().len();
                    saved_chars += before_len.saturating_sub(after_len);
                }
            }
            _ => {}
        }
    }
    saved_chars
}

#[derive(Debug, Clone)]
struct ReadFileCallMeta {
    raw_path: String,
    norm_path: String,
    offset: usize,
    limit: usize,
}

fn normalize_read_path_for_dedup(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    loop {
        let prev_len = s.len();
        while s.contains("//") {
            s = s.replace("//", "/");
        }
        while let Some(rest) = s.strip_prefix("./") {
            s = rest.to_string();
        }
        if s.len() == prev_len {
            break;
        }
    }
    s
}

fn extract_read_str(args: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(|v| v.as_str()) {
            let t = s.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn extract_read_u64(args: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(v) = args.get(*k) {
            if let Some(n) = v.as_u64() {
                return Some(n);
            }
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.trim().parse::<u64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn parse_read_file_call_meta(call: &Value) -> Option<(String, ReadFileCallMeta)> {
    let id = call
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let name = call
        .pointer("/function/name")
        .and_then(|v| v.as_str())
        .or_else(|| call.get("name").and_then(|v| v.as_str()))
        .map(str::trim)?;
    let lower_name = name.to_ascii_lowercase();
    if !matches!(
        lower_name.as_str(),
        "read_file" | "view_file" | "open_file" | "cat_file" | "fs_inspect"
    ) {
        return None;
    }
    let raw_args = call
        .pointer("/function/arguments")
        .or_else(|| call.get("arguments"))?;
    let parsed_args: Value = match raw_args {
        Value::String(s) => serde_json::from_str::<Value>(s).ok()?,
        Value::Object(_) => raw_args.clone(),
        _ => return None,
    };
    if lower_name == "fs_inspect" {
        let op = extract_read_str(&parsed_args, &["op", "action"])
            .unwrap_or_else(|| "read".to_string())
            .to_ascii_lowercase();
        if matches!(
            op.as_str(),
            "ls" | "list" | "dir" | "tree" | "rg" | "grep" | "search" | "glob" | "find"
        ) {
            return None;
        }
    }
    let raw_path = extract_read_str(&parsed_args, &["path", "file_path", "file", "filename"])?;
    let norm_path = normalize_read_path_for_dedup(&raw_path);
    if norm_path.is_empty() {
        return None;
    }
    let offset = extract_read_u64(
        &parsed_args,
        &["offset", "start_line", "line", "from_line", "from"],
    )
    .unwrap_or(1)
    .max(1) as usize;
    let limit = if let Some(lim) = extract_read_u64(
        &parsed_args,
        &["limit", "max_lines", "num_lines", "lines", "count"],
    ) {
        lim
    } else if let Some(end) = extract_read_u64(&parsed_args, &["end_line", "to_line", "to"]) {
        if end >= offset as u64 {
            end - offset as u64 + 1
        } else {
            200
        }
    } else {
        200
    }
    .clamp(1, 500) as usize;

    Some((
        id.to_string(),
        ReadFileCallMeta {
            raw_path,
            norm_path,
            offset,
            limit,
        },
    ))
}

fn is_valid_read_file_output(content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return false;
    }
    const EXCLUDED_PREFIXES: &[&str] = &[
        "read_file error:",
        "DENIED",
        "[superseded:",
        "[cancelled:",
        "[not executed:",
        "[tool call interrupted",
        "Blocked by ",
        "Error:",
        "error:",
        "[HARNESS LOOP GUARD:",
        "[deferred",
    ];
    !EXCLUDED_PREFIXES.iter().any(|p| trimmed.starts_with(p))
}

/// Deduplicate repeated `read_file` tool outputs in `1..cutoff` when an identical
/// `(normalized_path, offset, limit)` read has a newer valid output later in `1..msgs.len()`.
/// Scans sequentially so reused `tool_call_id`s across separate `assistant(tool_calls)` blocks
/// never misattribute a non-read tool result to an earlier `read_file`.
fn deduplicate_read_file_outputs(msgs: &mut [ChatMessage], cutoff: usize) -> usize {
    let mut active_calls: HashMap<String, Option<ReadFileCallMeta>> = HashMap::new();
    let mut last_valid_idx: HashMap<(String, usize, usize), usize> = HashMap::new();
    let mut matched_meta_by_msg_idx: HashMap<usize, ReadFileCallMeta> = HashMap::new();

    for (idx, msg) in msgs.iter().enumerate().skip(1) {
        if msg.role == "assistant" {
            active_calls.clear();
            if let Some(arr) = msg.tool_calls.as_ref().and_then(|v| v.as_array()) {
                for call in arr {
                    let id = call
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(id) = id {
                        let meta = parse_read_file_call_meta(call).map(|(_, m)| m);
                        active_calls.insert(id.to_string(), meta);
                    }
                }
            }
            continue;
        }
        if msg.role == "user" {
            active_calls.clear();
            continue;
        }
        if msg.role != "tool" {
            continue;
        }
        let Some(tc_id) = msg
            .tool_call_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if let Some(Some(meta)) = active_calls.get(tc_id) {
            if is_valid_read_file_output(&msg.content) {
                last_valid_idx.insert((meta.norm_path.clone(), meta.offset, meta.limit), idx);
            }
            if idx < cutoff {
                matched_meta_by_msg_idx.insert(idx, meta.clone());
            }
        }
    }
    if last_valid_idx.is_empty() || matched_meta_by_msg_idx.is_empty() {
        return 0;
    }

    let mut saved_chars = 0usize;
    for (idx, meta) in matched_meta_by_msg_idx {
        let key = (meta.norm_path.clone(), meta.offset, meta.limit);
        if last_valid_idx
            .get(&key)
            .copied()
            .is_some_and(|last| last > idx)
        {
            let replacement = format!(
                "[superseded: earlier read_file('{}', offset={}, limit={}) — newer read appears later in context]",
                meta.raw_path, meta.offset, meta.limit
            );
            if replacement.len() < msgs[idx].content.len() {
                saved_chars += msgs[idx].content.len() - replacement.len();
                msgs[idx].content = replacement;
            }
        }
    }
    saved_chars
}

/// Compact a single message in place (reasoning, oversized tool-call arguments, long tool
/// output or long prose), returning approximate characters saved.
fn compact_single_message(msg: &mut ChatMessage) -> usize {
    let mut saved_chars = 0usize;
    if let Some(r) = msg.reasoning_content.take() {
        saved_chars += r.len();
    }
    if let Some(tc) = msg.tool_calls.as_mut() {
        saved_chars += compact_tool_calls_value(tc);
    }
    if msg.role == "tool" && msg.content.len() > 800 {
        let old_len = msg.content.len();
        let head_end = msg.content.floor_char_boundary(360.min(old_len));
        let tail_start = msg.content.ceil_char_boundary(old_len.saturating_sub(240));
        let head = &msg.content[..head_end];
        let tail = &msg.content[tail_start..];
        let compacted = format!(
            "{head}\n... [compacted {old_len} chars from earlier round to stay within context window; use read_session to inspect verbatim] ...\n{tail}"
        );
        saved_chars += old_len.saturating_sub(compacted.len());
        msg.content = compacted;
    }
    // Long conversation messages (not just tool output) are what actually fill a multi-hour
    // session. Trim those too, keeping head + tail so decisions and conclusions survive.
    if msg.role != "tool" && msg.content.len() > 2400 {
        let old_len = msg.content.len();
        let head_end = msg.content.floor_char_boundary(800.min(old_len));
        let tail_start = msg.content.ceil_char_boundary(old_len.saturating_sub(400));
        let head = &msg.content[..head_end];
        let tail = &msg.content[tail_start..];
        let compacted = format!(
            "{head}\n... [compacted {old_len} chars from earlier message to stay within context window; use read_session to inspect verbatim] ...\n{tail}"
        );
        saved_chars += old_len.saturating_sub(compacted.len());
        msg.content = compacted;
    }
    saved_chars
}

/// Compact earlier tool outputs, oversized tool-call arguments, and long messages in-place while
/// preserving the system prompt (index 0) and the last `keep_tail` messages verbatim. Deduplicates
/// earlier `read_file` outputs superseded by a newer valid read before head/tail compaction.
/// Returns approximate characters saved.
pub(crate) fn compact_intra_turn_messages(msgs: &mut [ChatMessage], keep_tail: usize) -> usize {
    let cutoff = msgs.len().saturating_sub(keep_tail);
    let mut saved_chars = deduplicate_read_file_outputs(msgs, cutoff);
    for msg in msgs.iter_mut().take(cutoff).skip(1) {
        saved_chars += compact_single_message(msg);
    }
    saved_chars
}

/// Build a persistence-ready compaction snapshot from a pre-sliced history (`&msgs[1..]`,
/// excluding message 0 system prompt): excludes messages at `excluded_rel_indices` (0-based
/// relative to `msgs`), and strips `images` only strictly before `active_user_rel_idx`
/// (mapped to its filtered output index, or falling back to the last `role == "user"` message
/// when `active_user_rel_idx` is `None` or excluded) so active-turn user images survive
/// `continue_turn` approval resumes even when synthetic user tail notes sit after it.
pub fn build_compaction_snapshot(
    msgs: &[ChatMessage],
    excluded_rel_indices: &[usize],
    active_user_rel_idx: Option<usize>,
) -> Vec<ChatMessage> {
    let mut out = Vec::with_capacity(msgs.len());
    let mut mapped_active_user_idx: Option<usize> = None;

    for (orig_idx, msg) in msgs.iter().enumerate() {
        if excluded_rel_indices.contains(&orig_idx) {
            continue;
        }
        let out_idx = out.len();
        if active_user_rel_idx == Some(orig_idx) {
            mapped_active_user_idx = Some(out_idx);
        }
        out.push(msg.clone());
    }

    let keep_images_from_out_idx =
        mapped_active_user_idx.or_else(|| out.iter().rposition(|m| m.role == "user"));
    match keep_images_from_out_idx {
        Some(keep_idx) => {
            for m in &mut out[..keep_idx] {
                m.images = None;
            }
        }
        None => {
            for m in &mut out {
                m.images = None;
            }
        }
    }
    out
}

/// A single tail message above this estimated token size may be compacted even when it sits
/// inside the verbatim `keep_tail` window during an overflow recovery.
const OVERSIZED_TAIL_MESSAGE_TOKENS: usize = 8_000;

/// Emergency context-overflow compaction shared between main turns and subagents:
/// first trims earlier messages in-place, and if the history still exceeds `drop_threshold_tokens`
/// (or if `saved == 0` so in-place trimming freed nothing on an actual provider overflow)
/// drops the oldest non-system messages aligned to a clean `user` boundary so retries never send
/// orphaned `role: "tool"` messages. The last `keep_user_msgs` `user` messages may be trimmed but
/// are never dropped: they go right after the note that lists what was.
pub(crate) fn compact_messages_on_overflow(
    msgs: &mut Vec<ChatMessage>,
    drop_threshold_tokens: usize,
    keep_user_msgs: usize,
) -> usize {
    compact_messages_on_overflow_with_tracked(msgs, drop_threshold_tokens, keep_user_msgs, &mut [])
}

/// Same as [`compact_messages_on_overflow`], while keeping `tracked_abs_indices` (absolute
/// indices into `msgs`, e.g. active user message and unpersisted draft messages) synchronized
/// across any drained/spliced prefix drops or tool-history sanitization.
pub(crate) fn compact_messages_on_overflow_with_tracked(
    msgs: &mut Vec<ChatMessage>,
    target_tokens: usize,
    keep_recent_user: usize,
    tracked_abs_indices: &mut [Option<usize>],
) -> usize {
    let mut saved = compact_intra_turn_messages(msgs, 4);
    // If the prompt still exceeds the live threshold, allow trimming an oversized tail
    // message (e.g. a 24 KB read_file or 64 KB subagent result inside the keep_tail window)
    // that in-place earlier trimming cannot touch.
    if estimate_messages_tokens(msgs) > target_tokens && msgs.len() > 1 {
        let start = msgs.len().saturating_sub(4).max(1);
        for msg in msgs[start..].iter_mut() {
            if estimate_message_tokens(msg) > OVERSIZED_TAIL_MESSAGE_TOKENS {
                saved += compact_single_message(msg);
            }
        }
    }
    let needs_drop =
        msgs.len() > 6 && (estimate_messages_tokens(msgs) > target_tokens || saved == 0);
    if needs_drop {
        let mut drop_end = msgs.len().saturating_sub(4);
        // Align `drop_end` forward to a non-tool boundary (preferring a `user` message) so we
        // never slice right between an assistant(tool_calls) and its following role="tool" replies.
        if drop_end < msgs.len() && msgs[drop_end].role == "tool" {
            if let Some(next_user) = msgs[drop_end..].iter().position(|m| m.role == "user") {
                drop_end += next_user;
            } else {
                // Walk backward to include the owning assistant(tool_calls) message.
                while drop_end > 1 && msgs[drop_end].role == "tool" {
                    drop_end -= 1;
                }
            }
        }
        let keep_from = msgs
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == "user")
            .rev()
            .take(keep_recent_user)
            .last()
            .map_or(msgs.len(), |(i, _)| i);
        let (mut kept, mut kept_orig_indices, mut dropped) = (Vec::new(), Vec::new(), Vec::new());
        for (i, m) in msgs.iter().enumerate().take(drop_end).skip(1) {
            if i >= keep_from && m.role == "user" {
                kept.push(m.clone());
                kept_orig_indices.push(i);
            } else {
                dropped.push(m);
            }
        }
        if !dropped.is_empty() && drop_end < msgs.len() {
            let dropped_chars: usize = dropped.iter().map(|m| m.content.len()).sum();
            let dropped_count = dropped.len();
            // Build a compact Turn Map (Session Tier 1) of dropped user turns so the model can
            // retrieve any earlier turn verbatim via `search_session` / `read_session`.
            let mut turn_map_lines: Vec<String> = Vec::new();
            let mut turn_num = 0usize;
            for m in dropped {
                if m.role == "user" {
                    turn_num += 1;
                    if turn_map_lines.len() < 25 {
                        let preview: String = m
                            .content
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(90)
                            .collect();
                        if !preview.is_empty() {
                            turn_map_lines.push(format!("  T{turn_num}: {preview}"));
                        }
                    }
                }
            }
            let turn_map_block = if turn_map_lines.is_empty() {
                String::new()
            } else {
                let extra = if turn_num > turn_map_lines.len() {
                    format!(
                        "\n  ... ({} additional dropped turns; call read_session() for full Turn Map)",
                        turn_num - turn_map_lines.len()
                    )
                } else {
                    String::new()
                };
                format!("\nDropped Turn Map:\n{}{extra}", turn_map_lines.join("\n"))
            };
            msgs.drain(1..drop_end);
            msgs.insert(
                1,
                ChatMessage {
                    role: "user".to_string(),
                    content: format!(
                        "[Harness: context overflow — dropped {dropped_count} oldest messages (~{} est. tokens) to fit the context window. Recent messages are preserved verbatim; full history remains in sessions.db — use search_session(query) or read_session(start_turn, end_turn) to retrieve any earlier turn verbatim.{turn_map_block}]",
                        dropped_chars / 4
                    ),
                    reasoning_content: None,
                    tool_call_id: None,
                    name: None,
                    tool_calls: None,
                    images: None,
                    tir_hops: None,
                },
            );
            let kept_len = kept.len();
            msgs.splice(2..2, kept);
            for slot in tracked_abs_indices.iter_mut() {
                if let Some(orig) = *slot {
                    if orig == 0 {
                        *slot = Some(0);
                    } else if orig < drop_end {
                        *slot = kept_orig_indices
                            .iter()
                            .position(|&k| k == orig)
                            .map(|pos| 2 + pos);
                    } else {
                        *slot = Some(orig + 2 + kept_len - drop_end);
                    }
                }
            }
            // Defensive pass: guarantee zero orphaned `role: "tool"` messages survive into retry.
            let _ = sanitize_tool_call_history_with_tracked(msgs, tracked_abs_indices);
            saved += dropped_chars.max(dropped_count);
        }
    }
    saved
}

/// Remove the reasoning of finished turns: every message before index `finished_end`.
/// Returns the bytes removed.
pub(crate) fn drop_completed_turns_reasoning(
    msgs: &mut [ChatMessage],
    finished_end: usize,
) -> usize {
    msgs.iter_mut()
        .take(finished_end)
        .filter_map(|m| m.reasoning_content.take())
        .map(|r| r.len())
        .sum()
}

/// Prefix-cache-safe completed-turn cleanup: strips prior turns' inline `images` and, unless
/// `keep_reasoning` is set, their `reasoning_content`, while leaving all prior `tool` and
/// `assistant`/`user` message content byte-for-byte immutable so prefix caches stay hot
/// across turns. Set `keep_reasoning` for models whose engine renders past reasoning
/// (`ModelProfile::renders_past_reasoning`); other chat templates already omit it.
/// Returns estimated tokens saved from stripped reasoning blocks.
pub fn strip_completed_turns_ephemera(history: &mut [ChatMessage], keep_reasoning: bool) -> u64 {
    let Some(last_user_idx) = history.iter().rposition(|m| m.role == "user") else {
        return 0;
    };
    let bytes_saved = if keep_reasoning {
        0
    } else {
        drop_completed_turns_reasoning(history, last_user_idx) as u64
    };
    for msg in history[..last_user_idx].iter_mut() {
        if let Some(imgs) = msg.images.take() {
            if !imgs.is_empty() && msg.content.trim().is_empty() {
                msg.content = "[attached image omitted from prior turn]".to_string();
            }
        }
    }
    bytes_saved / 4
}

/// Same as `fold_completed_turns_history_with_todos`, returning `(folded_messages, est_tokens_saved)`
/// so outer harness KV folding is accurately reflected in RSI telemetry.
pub fn fold_completed_turns_history_with_stats(
    history: &mut [ChatMessage],
    todos: &[TodoItem],
) -> (u32, u64) {
    const FOLD_THRESHOLD_BYTES: usize = 6144;
    const KEEP_RECENT_USER_TURNS: usize = 3;
    const FOLD_HEAD_BYTES: usize = 480;
    const FOLD_TAIL_BYTES: usize = 280;

    let user_positions: Vec<usize> = history
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (m.role == "user").then_some(i))
        .collect();
    let Some(&last_user_idx) = user_positions.last() else {
        return (0, 0);
    };
    // Keep tool outputs for the active turn plus the 2 preceding completed turns verbatim.
    let tool_fold_cutoff_idx = if user_positions.len() > KEEP_RECENT_USER_TURNS {
        user_positions[user_positions.len() - KEEP_RECENT_USER_TURNS]
    } else {
        0
    };

    let mut folded_count: u32 = 0;
    let mut bytes_saved: u64 = 0;
    let _ = todos; // Never mutate old prefix messages with live mutable todos (preserves KV prefix cache).
    for (idx, msg) in history[..last_user_idx].iter_mut().enumerate() {
        if let Some(rc) = msg.reasoning_content.take() {
            if !rc.is_empty() {
                bytes_saved = bytes_saved.saturating_add(rc.len() as u64);
            }
        }
        if let Some(imgs) = msg.images.take() {
            if !imgs.is_empty() && msg.content.trim().is_empty() {
                msg.content = "[attached image omitted from prior turn]".to_string();
            }
        }
        if idx < tool_fold_cutoff_idx
            && msg.role == "tool"
            && msg.content.len() > FOLD_THRESHOLD_BYTES
        {
            let orig_len = msg.content.len();
            let line_count = msg.content.lines().count();
            let tool_name = msg.name.as_deref().unwrap_or("tool");
            let head_end = msg.content.floor_char_boundary(FOLD_HEAD_BYTES);
            let tail_start = msg
                .content
                .ceil_char_boundary(orig_len.saturating_sub(FOLD_TAIL_BYTES));
            let head = &msg.content[..head_end];
            let tail = &msg.content[tail_start..];
            msg.content = format!(
                "[folded prior tool output ({tool_name}): {orig_len} bytes, {line_count} lines]\n{head}\n...\n{tail}"
            );
            bytes_saved =
                bytes_saved.saturating_add(orig_len.saturating_sub(msg.content.len()) as u64);
            folded_count += 1;
        }
    }
    (folded_count, bytes_saved / 4)
}

/// Normalize assistant text for duplicate-output detection: lowercase with all
/// whitespace runs collapsed, so a re-generated reply that differs only in
/// case or spacing still counts as the same message.
pub(crate) fn normalize_assistant_output(content: &str) -> String {
    content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Tool calls as `(name, arguments)` in the normalized form the loop guard compares.
pub(crate) fn planned_calls(calls: &[crate::llm::ToolCall]) -> Vec<(String, Value)> {
    calls
        .iter()
        .map(|raw| {
            let call = crate::tool_adapt::normalize_tool_call(raw);
            let args = serde_json::from_str(call.arguments.trim())
                .unwrap_or_else(|_| Value::Object(Default::default()));
            (call.name, args)
        })
        .collect()
}

/// Canonicalize a JSON value with recursively sorted object keys so identical tool
/// arguments hash to the exact same string regardless of key order or whitespace.
pub(crate) fn canonical_json_string(val: &Value) -> String {
    match val {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = serde_json::to_string(k).map(|s| out.push_str(&s));
                out.push(':');
                out.push_str(&canonical_json_string(&map[*k]));
            }
            out.push('}');
            out
        }
        Value::Array(arr) => {
            let mut out = String::from("[");
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json_string(item));
            }
            out.push(']');
            out
        }
        other => other.to_string(),
    }
}

/// Read-only tools that are legitimately repeated with identical arguments during normal
/// work (a snapshot after each click, re-reading a file after an edit, health/agent probes).
/// They still trip a runaway guard, but only at the higher CUA-style bounds instead of the
/// strict 2-consecutive / 3-total duplicate-call block.
pub(crate) fn is_read_only_repeatable_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "browser_snapshot"
            | "mcp__browser__browser_snapshot"
            | "read_file"
            | "view_image"
            | "search_files"
            | "sys_probe"
            | "fs_inspect"
            | "mcp__fleet__fleet_list_agents"
            | "mcp__fleet__fleet_health"
    )
}

pub(crate) fn is_polling_tool_call(tool_name: &str, args: &Value) -> bool {
    if matches!(
        tool_name,
        "mcp__fleet__fleet_message_status" | "bg_task" | "job" | "subagent"
    ) {
        if tool_name == "mcp__fleet__fleet_message_status" {
            return true;
        }
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        return matches!(
            action.as_str(),
            "wait" | "inspect" | "poll" | "logs" | "status" | "list"
        );
    }
    if tool_name == "terminal" {
        return args
            .get("command")
            .and_then(|v| v.as_str())
            .is_some_and(crate::runtime::turn_loop::is_waiting_shell_cmd);
    }
    false
}

/// True for stateful GUI computer-use actions where repeating identical arguments
/// (e.g. clicking Rotate twice, stepping through pages, toggling a panel on/off)
/// mutates UI state rather than spinning on a read-only no-op.
pub(crate) fn is_stateful_cua_tool_call(tool_name: &str, args: &Value) -> bool {
    let is_cua_action_name = |plugin: &str, tool: &str| -> bool {
        if !modesty_plugins::cua_telemetry::is_cua_tool(plugin, tool) {
            return false;
        }
        !matches!(
            tool,
            "cua_pointer_status"
                | "cua_pointer_ground"
                | "get_screen_size"
                | "list_windows"
                | "list_apps"
                | "get_desktop_state"
                | "get_window_state"
                | "get_cursor_position"
                | "verify_state"
                | "clipboard_read"
        )
    };
    if let Some(rest) = tool_name.strip_prefix("mcp__") {
        if let Some((plugin, tool)) = rest.split_once("__") {
            return is_cua_action_name(plugin, tool);
        }
    }
    if tool_name == "mcp_plugin" {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if action.eq_ignore_ascii_case("call") {
            let plugin = args.get("plugin").and_then(|v| v.as_str()).unwrap_or("");
            let tool = args.get("tool").and_then(|v| v.as_str()).unwrap_or("");
            return is_cua_action_name(plugin, tool);
        }
    }
    false
}

/// How often one exact call may run again in a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepeatClass {
    /// Waiting on something else to finish.
    Poll,
    /// Desktop actions where the same click twice is two steps.
    StatefulCua,
    /// Reads that are normally asked again, such as a snapshot or a status.
    Repeatable,
    /// Any other call that changes nothing. Judged by whether its result still changes.
    Read,
    /// Everything that writes, sends or is unknown. Its result says nothing about whether
    /// doing it again is wanted, so it stays on a fixed count.
    Act,
}

impl RepeatClass {
    fn of(tool_name: &str, args: &Value, plugin_read_only: Option<bool>) -> Self {
        if is_polling_tool_call(tool_name, args) {
            return Self::Poll;
        }
        if is_stateful_cua_tool_call(tool_name, args) {
            return Self::StatefulCua;
        }
        if is_read_only_repeatable_tool(tool_name) || plugin_read_only == Some(true) {
            return Self::Repeatable;
        }
        let reads = if tool_name == "terminal" {
            args.get("command")
                .and_then(|v| v.as_str())
                .is_some_and(crate::runtime::turn_loop::is_read_only_shell_cmd)
        } else {
            crate::parallel_tools::classify_tool_mutability(tool_name, args, plugin_read_only)
                == crate::parallel_tools::ToolMutability::ReadOnly
        };
        if reads {
            Self::Read
        } else {
            Self::Act
        }
    }

    fn changes_nothing(self) -> bool {
        matches!(self, Self::Poll | Self::Repeatable | Self::Read)
    }
}

/// What one exact `(tool, arguments)` call has done so far in this turn.
#[derive(Debug)]
struct CallRecord {
    class: RepeatClass,
    /// Times it was let through.
    runs: usize,
    /// Runs in a row that returned the same result. A run with no recorded result counts as
    /// the same, so a missing result can never keep a loop going.
    same_result_runs: usize,
    last_result: Option<u64>,
}

fn is_file_edit_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "edit_file" | "write_file" | "apply_verified_diff"
    )
}

/// Per-turn tool-call doom-loop circuit breaker.
///
/// Blocks an exact call that repeats without getting anywhere: the same read with the same
/// result and no change in between, or the same action again and again. It blocks that call
/// only; the tool stays usable. A tool is switched off for the turn only when it keeps
/// failing with the same error or sends broken arguments. A turn that does nothing but
/// repeat is forced into a wrap-up reply, while new work takes back earlier strikes.
#[derive(Debug, Default)]
pub(crate) struct ToolLoopGuard {
    last_call_sig: Option<String>,
    consecutive_same_call: usize,
    calls: HashMap<String, CallRecord>,
    recent_sigs: std::collections::VecDeque<String>,
    per_tool_error_streaks: HashMap<String, (String, usize)>,
    recent_preambles: std::collections::VecDeque<String>,
    seen_outputs: Vec<String>,
    /// Normalized replies that came with tool calls: descriptions of a step, not answers.
    step_outputs: std::collections::HashSet<String>,
    consecutive_repeat_nudges: usize,
    total_repeat_nudges: usize,
    tool_trip_counts: HashMap<String, usize>,
    pub(crate) suppressed_tools: std::collections::HashSet<String>,
    total_trips: usize,
}

impl ToolLoopGuard {
    // A second CONSECUTIVE call with identical (tool, canonical args) in the same turn is a
    // duplicate: nothing ran in between that could change its result, so the first repeat is
    // blocked. Other repeats use TOTAL_SAME_CALL_LIMIT, which for reads counts only runs that
    // returned the same result. Polling, stateful and repeatable tools have higher limits.
    const CONSECUTIVE_CALL_LIMIT: usize = 2;
    const TOTAL_SAME_CALL_LIMIT: usize = 3;
    const POLLING_CONSECUTIVE_LIMIT: usize = 12;
    const CUA_STATEFUL_CONSECUTIVE_LIMIT: usize = 8;
    const READONLY_REPEATABLE_CONSECUTIVE_LIMIT: usize = 8;
    const READONLY_REPEATABLE_TOTAL_LIMIT: usize = 16;
    /// Ceiling for a read whose result is new every time, such as one that prints the time.
    const CHANGING_READ_TOTAL_LIMIT: usize = 17;
    const CONSECUTIVE_ERROR_LIMIT: usize = 3;
    const MAX_TOTAL_TRIPS: usize = 4;
    const RECENT_SIG_WINDOW: usize = 20;
    const MAX_CONSECUTIVE_REPEAT_NUDGES: usize = 2;
    const MAX_TOTAL_REPEAT_NUDGES: usize = 6;

    pub(crate) fn is_mutating_sig(sig: &str) -> bool {
        sig.starts_with("edit_file::")
            || sig.starts_with("write_file::")
            || sig.starts_with("apply_verified_diff::")
    }

    /// Detect repeating multi-tool cycles of period 2..=4 (e.g. `A,B,C,A,B,C`) in `recent_sigs`.
    /// A cycle in which a read came back with something new is progress, not a loop.
    pub(crate) fn detect_recent_cycle(&self) -> Option<usize> {
        let n = self.recent_sigs.len();
        (2..=4).find(|&p| {
            n >= 2 * p
                && (0..p).all(|i| {
                    let sig = &self.recent_sigs[n - p + i];
                    // The newest call has not run yet, so it has one run fewer to show.
                    let needed = if i + 1 == p { 1 } else { 2 };
                    *sig == self.recent_sigs[n - 2 * p + i]
                        && self.calls.get(sig).is_none_or(|c| {
                            c.class != RepeatClass::Read || c.same_result_runs >= needed
                        })
                })
        })
    }

    /// [`Self::check_call`] for a call that is not a plugin tool.
    #[cfg(test)]
    pub(crate) fn check_before_exec(&mut self, tool_name: &str, args: &Value) -> Option<String> {
        self.check_call(tool_name, args, None)
    }

    /// Check whether this tool call should be short-circuited BEFORE execution.
    /// Returns `Some(synthetic_message)` when blocked. `plugin_read_only` is the registry's
    /// flag for a plugin tool, and `None` for anything else.
    pub(crate) fn check_call(
        &mut self,
        tool_name: &str,
        args: &Value,
        plugin_read_only: Option<bool>,
    ) -> Option<String> {
        let sig = format!("{tool_name}::{}", canonical_json_string(args));
        let class = RepeatClass::of(tool_name, args, plugin_read_only);

        if self.last_call_sig.as_deref() == Some(sig.as_str()) {
            self.consecutive_same_call += 1;
        } else {
            self.last_call_sig = Some(sig.clone());
            self.consecutive_same_call = 1;
        }
        if self.recent_sigs.len() >= Self::RECENT_SIG_WINDOW {
            self.recent_sigs.pop_front();
        }
        self.recent_sigs.push_back(sig.clone());

        if self.suppressed_tools.contains(tool_name) {
            self.total_trips += 1;
            return Some(format!(
                "[HARNESS LOOP GUARD: `{tool_name}` is switched off for the rest of this turn because it kept failing the same way, so this call was not run. \
                 Use a different tool, or tell the user what you have and what is blocked.]"
            ));
        }

        let (consecutive_limit, total_limit) = match class {
            RepeatClass::Poll => (
                Self::POLLING_CONSECUTIVE_LIMIT,
                Self::POLLING_CONSECUTIVE_LIMIT + 4,
            ),
            RepeatClass::StatefulCua => (
                Self::CUA_STATEFUL_CONSECUTIVE_LIMIT,
                Self::CUA_STATEFUL_CONSECUTIVE_LIMIT + 4,
            ),
            RepeatClass::Repeatable => (
                Self::READONLY_REPEATABLE_CONSECUTIVE_LIMIT,
                Self::READONLY_REPEATABLE_TOTAL_LIMIT,
            ),
            RepeatClass::Read => (
                Self::CONSECUTIVE_CALL_LIMIT,
                Self::CHANGING_READ_TOTAL_LIMIT,
            ),
            RepeatClass::Act => (Self::CONSECUTIVE_CALL_LIMIT, Self::TOTAL_SAME_CALL_LIMIT),
        };
        let cycle_period = matches!(class, RepeatClass::Read | RepeatClass::Act)
            .then(|| self.detect_recent_cycle())
            .flatten();
        let record = self.calls.entry(sig).or_insert(CallRecord {
            class,
            runs: 0,
            same_result_runs: 0,
            last_result: None,
        });

        let reason = if let Some(p) = cycle_period {
            format!(
                "Blocked repeating {p}-step tool call cycle involving `{tool_name}`. \
                 The same steps ran before with the same results, and going round again will not change them."
            )
        } else if self.consecutive_same_call >= consecutive_limit {
            if consecutive_limit == Self::CONSECUTIVE_CALL_LIMIT {
                let wait = if tool_name == "terminal" && class == RepeatClass::Read {
                    " If you are waiting for something else to change it, wait first: `sleep 20; <the same command>`."
                } else {
                    ""
                };
                format!(
                    "Blocked duplicate call to `{tool_name}` with identical arguments. \
                     This exact call was already made earlier in this turn and nothing has run since, so its result is above.{wait}"
                )
            } else {
                format!(
                    "Blocked repeated call to `{tool_name}`: the same call {} times in a row.",
                    self.consecutive_same_call
                )
            }
        } else if class == RepeatClass::Read
            && record.same_result_runs + 1 >= Self::TOTAL_SAME_CALL_LIMIT
        {
            format!(
                "Blocked repeated call to `{tool_name}` with identical arguments. \
                 It ran {} times with the same result, and nothing has been changed since.",
                record.same_result_runs
            )
        } else if record.runs + 1 >= total_limit {
            let why = if class == RepeatClass::Act {
                ", and it may change things"
            } else {
                ""
            };
            format!(
                "Blocked repeated call to `{tool_name}` with identical arguments. \
                 This exact call already ran {} times in this turn{why}.",
                record.runs
            )
        } else {
            record.runs += 1;
            record.same_result_runs += 1;
            return None;
        };

        self.total_trips += 1;
        Some(format!(
            "[HARNESS LOOP GUARD: {reason} \
             Use the result you have, make a different call (`{tool_name}` with other arguments still works), \
             or answer the user directly.]"
        ))
    }

    /// Record what a call returned, so a repeat can be judged by its result and not only
    /// counted. Pass the output as the tool gave it, before any harness text is added.
    pub(crate) fn note_result(&mut self, tool_name: &str, args: &Value, ok: bool, output: &str) {
        use std::hash::{Hash, Hasher};
        let sig = format!("{tool_name}::{}", canonical_json_string(args));
        let Some(record) = self.calls.get_mut(&sig) else {
            return;
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (ok, output).hash(&mut hasher);
        let result = hasher.finish();
        if record.last_result.is_some_and(|prev| prev != result) {
            record.same_result_runs = 1;
        }
        record.last_result = Some(result);
        if !ok {
            return;
        }
        if record.runs == 1 {
            // A new call that worked is progress, so it takes back one strike.
            self.total_trips = self.total_trips.saturating_sub(1);
        }
        if !record.class.changes_nothing() && !is_file_edit_tool(tool_name) {
            // Something changed, so what was read before may read differently now.
            // `record_after_exec` does the same, more broadly, for file edits.
            let changes_nothing = |calls: &HashMap<String, CallRecord>, sig: &str| {
                calls.get(sig).is_some_and(|c| c.class.changes_nothing())
            };
            self.recent_sigs
                .retain(|sig| !changes_nothing(&self.calls, sig));
            self.calls.retain(|_, c| !c.class.changes_nothing());
        }
    }

    /// Record a malformed or truncated tool-call JSON argument error so repeated broken
    /// calls cannot bypass the loop guard and spin for all `max_tool_rounds`.
    ///
    /// These do not count toward `total_trips` wrap-up escalation: a few truncated JSON
    /// payloads (e.g. large `write_file` bodies) are a formatting failure, not the
    /// repeated-stuck-tool loop the wrap-up turn exists for.
    pub(crate) fn record_malformed_call(&mut self, tool_name: &str) {
        let trips_for_tool = self
            .tool_trip_counts
            .entry(tool_name.to_string())
            .or_insert(0);
        *trips_for_tool += 1;
        if *trips_for_tool >= 3 {
            self.suppressed_tools.insert(tool_name.to_string());
        }
    }

    /// True when this exact (tool, canonical args) call already ran earlier in
    /// this turn. Read-only peek: does not mutate guard state.
    #[cfg(test)]
    pub(crate) fn is_duplicate_call(&self, tool_name: &str, args: &Value) -> bool {
        let sig = format!("{tool_name}::{}", canonical_json_string(args));
        self.calls.contains_key(&sig)
    }

    /// Record an assistant generation for this turn and report whether it
    /// duplicates (exact after whitespace/case normalization) an assistant
    /// message already produced in this same turn. Short fragments (< 16
    /// normalized chars) are ignored so brief interjections are never flagged.
    pub(crate) fn note_assistant_output(&mut self, content: &str) -> bool {
        let norm = normalize_assistant_output(content);
        if norm.chars().count() < 16 {
            return false;
        }
        if self.seen_outputs.iter().any(|s| s == &norm) {
            return true;
        }
        self.seen_outputs.push(norm);
        false
    }

    /// Read-only peek matching `note_assistant_output`'s normalization.
    pub(crate) fn has_seen_assistant_output(&self, content: &str) -> bool {
        let norm = normalize_assistant_output(content);
        norm.chars().count() >= 16 && self.seen_outputs.iter().any(|s| s == &norm)
    }

    /// Record a generation and report whether it only repeats a step from earlier in this
    /// turn: the same words, with either no tool call or exactly the calls that just ran.
    ///
    /// Repeating a plain reply is not a repeated step. That is a finished answer given again
    /// after a harness check, and it should end the turn normally. Polling and stateful
    /// desktop calls are meant to repeat, so `check_call` alone limits those.
    pub(crate) fn repeats_a_step(&mut self, content: &str, calls: &[(String, Value)]) -> bool {
        let norm = normalize_assistant_output(content);
        let was_step = self.step_outputs.contains(&norm);
        let seen = self.note_assistant_output(content);
        if !calls.is_empty() {
            self.step_outputs.insert(norm);
        }
        let repeated = seen && was_step && (calls.is_empty() || self.calls_just_ran(calls));
        if !repeated {
            self.consecutive_repeat_nudges = 0;
        }
        repeated
    }

    /// True when `calls` are, in order, the last calls this turn made.
    fn calls_just_ran(&self, calls: &[(String, Value)]) -> bool {
        if calls.len() > self.recent_sigs.len()
            || calls
                .iter()
                .any(|(n, a)| is_polling_tool_call(n, a) || is_stateful_cua_tool_call(n, a))
        {
            return false;
        }
        let start = self.recent_sigs.len() - calls.len();
        calls
            .iter()
            .zip(self.recent_sigs.iter().skip(start))
            .all(|((name, args), sig)| *sig == format!("{name}::{}", canonical_json_string(args)))
    }

    /// The note that sends a model past a repeated step, or `None` once it has had its chances.
    pub(crate) fn next_repeat_nudge(&mut self, had_calls: bool) -> Option<String> {
        if self.consecutive_repeat_nudges >= Self::MAX_CONSECUTIVE_REPEAT_NUDGES
            || self.total_repeat_nudges >= Self::MAX_TOTAL_REPEAT_NUDGES
        {
            return None;
        }
        self.consecutive_repeat_nudges += 1;
        self.total_repeat_nudges += 1;
        Some(if had_calls {
            "[Harness note: your last message and tool call were identical to the step before, so the call was not run again. Its result is already above. Use that result and take the next, different step, or give the final answer if the work is finished. Do not repeat the same message.]"
        } else {
            "[Harness note: your last message repeated an earlier one and made no tool call, so nothing was done. If work remains, make the tool call for the next step now. If the work is finished, give the final answer from the results above. Do not repeat the same message.]"
        }.to_string())
    }

    /// Detect when the model repeats the exact same assistant preamble text across
    /// consecutive tool rounds (e.g. Qwen4 repeating a 175-char intro on every turn).
    pub(crate) fn note_assistant_preamble(&mut self, content: &str) -> bool {
        let norm: String = content
            .trim()
            .chars()
            .take(200)
            .collect::<String>()
            .to_ascii_lowercase();
        if norm.len() < 40 {
            return false;
        }
        let prev_matches = self.recent_preambles.iter().filter(|p| *p == &norm).count();
        if self.recent_preambles.len() >= 8 {
            self.recent_preambles.pop_front();
        }
        self.recent_preambles.push_back(norm);
        if prev_matches >= 2 {
            self.total_trips += 1;
            return true;
        }
        false
    }

    /// Record tool execution result so identical consecutive errors also trip the breaker
    /// (even if arguments varied slightly or unrelated read tools ran in between).
    pub(crate) fn record_after_exec(
        &mut self,
        tool_name: &str,
        ok: bool,
        output: &str,
    ) -> Option<String> {
        if ok {
            // Reset repeat counters for verification/read commands after successful file edits
            // so iterative edit->test cycles (5+ cargo test runs) are never falsely blocked,
            // while keeping edit-call signatures so A->B->A edit oscillations are still caught.
            if matches!(
                tool_name,
                "edit_file" | "write_file" | "apply_verified_diff"
            ) {
                self.calls.retain(|sig, _| Self::is_mutating_sig(sig));
                self.recent_sigs.retain(|sig| Self::is_mutating_sig(sig));
                // Re-enable previously suppressed non-mutating verification tools (e.g. `terminal`
                // after 3 failed `cargo test` runs) once a real file edit has changed workspace state.
                self.suppressed_tools.retain(|name| {
                    matches!(
                        name.as_str(),
                        "edit_file" | "write_file" | "apply_verified_diff"
                    )
                });
                self.per_tool_error_streaks.retain(|name, _| {
                    matches!(
                        name.as_str(),
                        "edit_file" | "write_file" | "apply_verified_diff"
                    )
                });
                self.consecutive_same_call = 0;
                self.last_call_sig = None;
            }
            self.per_tool_error_streaks.remove(tool_name);
            return None;
        }
        if tool_name == "terminal" && is_bare_exit_status(output) {
            // `grep` finding nothing and `test` being false look the same here. Different
            // commands that fail without a word share no cause.
            return None;
        }
        let err_sig = format!("{tool_name}::{}", classify_tool_error_signature(output));
        let streak = match self.per_tool_error_streaks.get_mut(tool_name) {
            Some((prev_sig, count)) if prev_sig == &err_sig => {
                *count += 1;
                *count
            }
            _ => {
                self.per_tool_error_streaks
                    .insert(tool_name.to_string(), (err_sig, 1));
                1
            }
        };

        if streak >= Self::CONSECUTIVE_ERROR_LIMIT {
            self.total_trips += 1;
            let trips_for_tool = self
                .tool_trip_counts
                .entry(tool_name.to_string())
                .or_insert(0);
            *trips_for_tool += 1;
            self.suppressed_tools.insert(tool_name.to_string());
            return Some(format!(
                "\n\n[HARNESS LOOP GUARD: `{tool_name}` has failed with the same error {} times in a row and is now disabled for the rest of this turn. \
                 Switch to a different tool or respond directly to the user.]",
                streak
            ));
        }
        None
    }

    pub(crate) fn should_force_wrap_up(&self) -> bool {
        self.total_trips >= Self::MAX_TOTAL_TRIPS
    }

    #[cfg(test)]
    pub(crate) fn filter_tools(&self, base_tools: &[Value]) -> Option<Vec<Value>> {
        if self.suppressed_tools.is_empty() {
            return None;
        }
        Some(
            base_tools
                .iter()
                .filter(|t| {
                    t.pointer("/function/name")
                        .and_then(|v| v.as_str())
                        .map(|n| !self.suppressed_tools.contains(n))
                        .unwrap_or(true)
                })
                .cloned()
                .collect(),
        )
    }
}

/// True when a failed command said nothing beyond its exit status.
fn is_bare_exit_status(output: &str) -> bool {
    output
        .trim()
        .strip_prefix("command failed (")
        .and_then(|rest| rest.split_once("):"))
        .is_some_and(|(_, detail)| detail.trim().is_empty())
}

/// Normalize recurring tool error classes so consecutive failures of the same root cause
/// across different paths or arguments (for example `Permission denied` on 3 files in a
/// read-only directory) still trip `ToolLoopGuard::record_after_exec`.
fn classify_tool_error_signature(output: &str) -> String {
    let low = output.trim().to_ascii_lowercase();
    if low.contains(".git/index.lock") && low.contains("permission denied") {
        return "class:git_index_lock_permission_denied".to_string();
    }
    if low.contains("permission denied") || low.contains("os error 13") {
        return "class:permission_denied".to_string();
    }
    if low.contains("old_str must not be empty") {
        return "class:empty_old_str".to_string();
    }
    if low.contains("old_str not found") {
        return "class:old_str_not_found".to_string();
    }
    if low.contains("scheme 'file' is not allowed")
        || (low.contains("ssrf refused") && low.contains("file"))
    {
        return "class:ssrf_file_scheme".to_string();
    }
    if low.contains("unfinished message") || (low.contains("409") && low.contains("receipt")) {
        return "class:plugin_409_unfinished_message".to_string();
    }
    if low.contains("no module named") {
        return "class:plugin_missing_module".to_string();
    }
    if low.contains("timed out") {
        return "class:timeout".to_string();
    }
    low.chars().take(140).collect()
}

pub use modesty_llm::stream_helpers::{
    clean_generated_session_title, decode_partial_json_string, detect_stream_repetition_loop,
    extract_live_html_draft,
};

#[cfg(test)]
mod compaction_tests;
